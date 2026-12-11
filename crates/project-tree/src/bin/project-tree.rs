//! Standalone check of the project tree against a live hc core.
//!
//!   project-tree [--hc-host HOST|local] [--here NAME] [--interval SECS]
//!                [--width COLS] [--from FILE] [--save FILE] [--print]
//!
//! Only the tree, as herdr-tui draws it in its sidebar. Hover shows a
//! terminal's details in the footer; clicking a terminal attaches to it with
//! `hc attach` (ctrl+\ comes back), standing in for herdr-tui focusing its
//! pane. `r` refreshes, `q`/esc quits.

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use project_tree::{
    classify, on_mouse, render, rows, Action, Hits, Model, Palette, Row, Terminal, TerminalRef,
    ViewState,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use serde_json::{Map, Value};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Runs on the hc host: the inventory, then `address<TAB>hc get` per terminal.
const COLLECT: &str = r#"export PATH="$HOME/.local/bin:$PATH"
unset $(env | awk -F= '/^(HERDR_|HC_)/{print $1}')
ls=$(hc ls --json) || exit 1
printf '%s\n' "$ls" | tr -d '\n'; echo
printf '%s\n' "$ls" | grep -o '"address": *"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/' | while read -r a; do
  printf '%s\t' "$a"; hc get "$a" --json 2>/dev/null | tr -d '\n'; echo
done
"#;

struct Config {
    host: String,
    here: String,
    interval: Duration,
    width: u16,
    from: Option<String>,
    save: Option<String>,
    print: bool,
}

fn args() -> Result<Config, String> {
    let mut c = Config {
        host: "mac-m4".into(),
        here: String::new(),
        interval: Duration::from_secs(5),
        width: 0,
        from: None,
        save: None,
        print: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--hc-host" => c.host = value()?,
            "--here" => c.here = value()?,
            "--interval" => {
                c.interval = Duration::from_secs(value()?.parse().map_err(|_| "bad --interval")?)
            }
            "--width" => c.width = value()?.parse().map_err(|_| "bad --width")?,
            "--from" => c.from = Some(value()?),
            "--save" => c.save = Some(value()?),
            "--print" => c.print = true,
            "-h" | "--help" => {
                return Err(include_str!("project-tree.rs")
                    .lines()
                    .skip(2)
                    .take(8)
                    .map(|l| l.trim_start_matches("//!"))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if c.here.is_empty() {
        c.here = if c.host == "local" {
            "leon".into()
        } else {
            c.host.clone()
        };
    }
    Ok(c)
}

fn on_host(host: &str, script: &str, tty: bool) -> Command {
    let mut cmd = if host == "local" {
        let mut c = Command::new("sh");
        c.arg("-c").arg(script);
        c
    } else {
        let mut c = Command::new("ssh");
        c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"]);
        if tty {
            c.arg("-t");
        }
        c.arg(host).arg(format!("sh -c {}", quote(script)));
        c
    };
    for (key, _) in std::env::vars() {
        if key.starts_with("HERDR_") || key.starts_with("HC_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn safe_route(route: &str) -> bool {
    !route.is_empty()
        && route
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
}

/// The inventory JSON in `hc ls --json` shape, terminals merged with `hc get`.
fn fetch(host: &str) -> Result<Value, String> {
    let out = on_host(host, COLLECT, false)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let mut inventory: Value =
        serde_json::from_str(lines.next().unwrap_or("")).map_err(|e| format!("hc ls: {e}"))?;
    let mut full = std::collections::HashMap::new();
    for line in lines {
        if let Some((address, json)) = line.split_once('\t') {
            if let Ok(Value::Object(facts)) = serde_json::from_str(json) {
                full.insert(address.to_string(), facts);
            }
        }
    }
    if let Some(rows) = inventory.get_mut("terminals").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            let address = row
                .get("address")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            for (k, v) in full.remove(&address).unwrap_or_default() {
                if k != "address" {
                    row.insert(k, v);
                }
            }
        }
    }
    Ok(inventory)
}

fn terminals(inventory: &Value) -> Vec<Terminal> {
    inventory
        .get("terminals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let mut facts: Map<String, Value> = row.as_object()?.clone();
            let address = facts.remove("address")?.as_str()?.to_string();
            Some(Terminal { address, facts })
        })
        .collect()
}

struct App {
    config: Config,
    model: Model,
    view: ViewState,
    rows: Vec<Row>,
    hits: Hits,
    /// One line under the tree: source and age, or the last error/attach result.
    status: String,
    updated: Option<Instant>,
}

impl App {
    fn apply(&mut self, inventory: Value) {
        if let Some(path) = &self.config.save {
            let _ = std::fs::write(
                path,
                serde_json::to_vec_pretty(&inventory).unwrap_or_default(),
            );
        }
        self.model = classify(&terminals(&inventory), &self.config.here);
        self.rows = rows(&self.model, &self.view);
        self.updated = Some(Instant::now());
        self.status.clear();
    }

    fn draw(&mut self, buffer: &mut Buffer, area: Rect) {
        let palette = Palette::default();
        let width = if self.config.width == 0 {
            area.width
        } else {
            self.config.width.min(area.width)
        };
        let tree = Rect {
            width,
            height: area.height.saturating_sub(1),
            ..area
        };
        self.hits = render(&self.rows, &self.view, tree, buffer, &palette);
        let line = if self.status.is_empty() {
            let age = self.updated.map_or("loading…".into(), |t| {
                format!("{}s ago", t.elapsed().as_secs())
            });
            format!("{} · {age} · r refresh · q quit", self.config.host)
        } else {
            self.status.clone()
        };
        buffer.set_line(
            area.x,
            tree.bottom(),
            &Line::styled(line, Style::default().fg(palette.dim)),
            width,
        );
    }
}

fn restore() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
}

fn enter() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)
}

fn attach(host: &str, target: &TerminalRef) -> String {
    if !safe_route(&target.route) {
        return "refused: unexpected address".into();
    }
    restore();
    println!(
        "attaching {} — ctrl+\\ detaches and returns here",
        target.route
    );
    let script = format!(
        "export PATH=\"$HOME/.local/bin:$PATH\"; exec hc attach {}",
        target.route
    );
    let status = on_host(host, &script, true).status();
    let _ = enter();
    match status {
        Ok(s) if s.success() => String::new(),
        Ok(s) => format!("attach {} ended ({s})", target.route),
        Err(e) => format!("attach failed: {e}"),
    }
}

fn load(from: &Option<String>, host: &str) -> Result<Value, String> {
    match from {
        Some(path) => std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())),
        None => fetch(host),
    }
}

fn main() {
    let config = match args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if config.print {
        let inventory = load(&config.from, &config.host).unwrap_or_else(|e| {
            eprintln!("hc inventory unavailable: {e}");
            std::process::exit(1)
        });
        if let Some(path) = &config.save {
            let _ = std::fs::write(
                path,
                serde_json::to_vec_pretty(&inventory).unwrap_or_default(),
            );
        }
        let model = classify(&terminals(&inventory), &config.here);
        let area = Rect::new(0, 0, if config.width == 0 { 46 } else { config.width }, 40);
        let mut buffer = Buffer::empty(area);
        let view = ViewState::default();
        render(
            &rows(&model, &view),
            &view,
            area,
            &mut buffer,
            &Palette::default(),
        );
        let mut out = io::stdout().lock();
        for y in 0..area.height {
            let line: String = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
            if !line.trim().is_empty() && writeln!(out, "{}", line.trim_end()).is_err() {
                break;
            }
        }
        return;
    }
    let (tx, rx) = mpsc::channel::<Result<Value, String>>();
    let (refresh_tx, refresh_rx) = mpsc::channel::<()>();
    let (host, from, interval) = (config.host.clone(), config.from.clone(), config.interval);
    std::thread::spawn(move || loop {
        if tx.send(load(&from, &host)).is_err() {
            return;
        }
        let _ = refresh_rx.recv_timeout(interval);
    });

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        default_hook(info);
    }));
    if let Err(e) = enter() {
        eprintln!("terminal setup failed: {e}");
        return;
    }
    let mut terminal = match ratatui::Terminal::new(CrosstermBackend::new(io::stdout())) {
        Ok(t) => t,
        Err(e) => {
            restore();
            eprintln!("{e}");
            return;
        }
    };
    let mut app = App {
        config,
        model: Model::default(),
        view: ViewState::default(),
        rows: Vec::new(),
        hits: Hits::default(),
        status: String::new(),
        updated: None,
    };
    let mut dirty = true;
    let mut last_tick = Instant::now();
    loop {
        while let Ok(result) = rx.try_recv() {
            match result {
                Ok(inventory) => app.apply(inventory),
                Err(e) => app.status = format!("hc inventory unavailable: {e}"),
            }
            dirty = true;
        }
        if last_tick.elapsed() >= Duration::from_secs(1) {
            last_tick = Instant::now();
            dirty = true;
        }
        if dirty {
            let _ = terminal.draw(|f| {
                let area = f.area();
                app.draw(f.buffer_mut(), area);
            });
            dirty = false;
        }
        if !event::poll(Duration::from_millis(100)).unwrap_or(false) {
            continue;
        }
        let Ok(ev) = event::read() else { continue };
        match ev {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('r') => {
                    let _ = refresh_tx.send(());
                }
                _ => {}
            },
            Event::Mouse(mouse) => {
                let out = on_mouse(&mut app.view, &app.hits, mouse, 3);
                dirty |= out.repaint;
                if out.rows_changed {
                    app.rows = rows(&app.model, &app.view);
                }
                if let Some(Action::Focus(target)) = out.action {
                    app.status = attach(&app.config.host, &target);
                    let _ = terminal.clear();
                    let _ = refresh_tx.send(());
                    dirty = true;
                }
            }
            Event::Resize(..) => dirty = true,
            _ => {}
        }
    }
    restore();
    let _ = io::stdout().flush();
}
