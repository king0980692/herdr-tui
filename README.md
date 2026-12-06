# Herdr TUI

Herdr TUI is a terminal workspace for shell sessions and coding agents across machines. Keep a single terminal window open on your workstation, switch between local and remote workspaces, and reconnect after a viewer restart. Each shell or agent keeps running on the machine where it started.

## The Herdr stack

| Component | Where it runs | What it owns |
| --- | --- | --- |
| **Herdr TUI client** (`herdr-tui`) | In your terminal on the viewing machine | Keyboard and mouse input, screen rendering, the machine and agent lists, and the files dock UI. |
| **Presentation server** (`herdr-tui server`) | On the viewing machine, with a default session for Local and a separate `hcs-*` session for each shared machine it presents | The client and CLI sockets, the view of workspaces, tabs and panes, and the connection to the selected core. The client and server come from the same binary. |
| **Herdr Core** (`herdr-core`, also called `hc`) | On each machine that runs shells or agents | Terminal and process lifetimes, terminal streams, agent metadata, the machine registry, and shared layout documents. `hc serve` provides the core API. `hc hold` holds terminal resources. |
| **Plugin bridge** (`herdr-tui bridge-relay`) | In a hidden hc terminal on the machine that runs the remote plugin | A Unix socket for remote programs to call a limited set of presentation API methods. The relay sends requests back through an attached hc terminal stream. |
| **Files dock** (`herdr-tui sidebar --dock`) | On the machine whose files are shown | The file tree, source control and usage view. The sidebar is built into Herdr TUI and uses the plugin bridge when it runs remotely. |

```text
Viewing machine                              Remote machine

herdr-tui client
  ├─ Local presentation server ── hc connect ──► Local hc
  └─ Remote presentation server ────── SSH ──► Remote hc
                        ▲                         ├─ shell / coding agent
                        │     hc terminal stream  └─ bridge-relay ◄── files dock / plugin
                        └──────────────────────────────────┘
```

The remote presentation server runs beside the client. It reaches the remote core through an SSH connection carrying `herdr-core connect`. The host can also run its own `herdr-tui server` if someone opens a viewer there. Each shared core keeps its layout in the `herdr-app` document, which lets viewers attach to the same workspaces and live terminals. Detaching with `Ctrl+B`, then `Q`, or restarting a presentation server leaves hc-managed programs running. Closing a pane can terminate its program. Host shutdown ends live processes. With hc 0.1.23 or later, kept terminals can restart supported agents from saved OSC 7577 session reports.

### Remote helpers

The bridge provides a local socket to the remote files dock and plugins. The presentation server handles pane, tab, workspace and agent-reporting calls over the existing hc connection. The helper uses a Unix socket and the SSH-backed core transport, so there is no extra network listener to expose.

When a tagged viewer connects to a supported Linux source, it can download the matching `herdr-tui` helper, verify it against the release's `SHA256SUMS`, and refresh an older relay. Newer helpers stay in place. A helper update and a viewer update are separate operations. Run the updater on every machine where you launch a standalone viewer. Install and update `hc` separately.

## Install and connect

Install [Herdr Core](https://github.com/herdrdev/herdr-core) on the viewing machine and each source. Herdr TUI requires hc with `automatic_input` (0.1.18 or later). Releases test against hc 0.1.23. Check `hc --version` and make sure SSH can reach each remote host.

On macOS or Linux, put `~/.local/bin` on your `PATH` and install the updater:

```sh
mkdir -p ~/.local/bin
curl -fsSL -o ~/.local/bin/herdr-update \
  https://raw.githubusercontent.com/king0980692/herdr-tui/master/scripts/update.sh
chmod +x ~/.local/bin/herdr-update
herdr-update --dry-run
herdr-update
```

The updater chooses the appropriate architecture, verifies the release checksum, and installs `herdr-tui` and its bridge helper. It restarts the local presentation server. Reopen the TUI to use the new binary. Use `--tag TAG` to pin a release, `--dry-run` to verify a download, or `--no-restart` to install for a later restart. Install the helper manually with the updater on macOS sources that will be viewed remotely.

Register a remote source in hc and launch the viewer:

```sh
ssh workbox true
hc machine add workbox
herdr-tui
```

Use an SSH alias or hostname in place of `workbox`. Select it in the machine sidebar. `hc machine ls` shows the core's inventory. `herdr-tui machine list` shows the view from the TUI, including its connection status.

```sh
herdr-tui --machine workbox workspace list
herdr-tui --machine workbox workspace create --cwd /path/on/workbox --label project
```

`workspace list` returns JSON. For a supported Git checkout on the source, the workspace may include a `worktree` object. The sidebar uses the checkout's common Git directory to group linked worktrees with their main repository.

[Releases](https://github.com/king0980692/herdr-tui/releases) include macOS and Linux builds for arm64 and x86-64, and an experimental Windows x86-64 archive with its app-local ConPTY runtime. The shell updater supports macOS and Linux. Release automation builds Windows but has no live hc test on that platform. The `herdr-hc-*` asset is a separate local-only viewer build. Choose `herdr-tui-*` for the full multi-machine viewer. Both use the independently installed core.

For scheduled updates across machines, see [Herdr Stack Sync](docs/stack-sync.md).

## Configuration and troubleshooting

- `~/.local/bin/herdr-tui` is the installed viewer. `~/.local/share/herdr-native/bin/herdr-tui` is the bridge helper. The storage directories keep their original names so existing configuration, layout, bridge sockets and plugins carry forward.
- Settings and local presentation sockets live under `~/.config/herdr-native/`. Runtime bridge sockets live under `~/.local/state/herdr-native/run/`. Check the installed viewer with `herdr-tui --version` and the helper's release with `cat ~/.local/share/herdr-native/bin/.release`.
- If a machine is unreachable, check SSH and that `herdr-core` is installed on the source. If the source connects but its files dock is unavailable, check the bridge helper and relaunch the viewer after updating.
- The default files dock toggle is `Ctrl+B`, then `F`. `Ctrl+B`, then `Shift+F` moves focus into or out of the dock.

## Build from source

The full viewer uses the Cargo feature `native-entry`. `hc-entry` builds the local-only `herdr-hc` variant. Cargo retains the `herdr` build target, which the release workflow packages with the variant's name.

```sh
cargo build --release --locked --features native-entry
install -m 755 target/release/herdr ~/.local/bin/herdr-tui
```

Run `just test` for the test suite. The [release workflow](.github/workflows/herdr-hc-release.yml) builds both variants from `herdr-hc-*` tags following Linux and macOS checks. The repository carries English documentation. See [connecting machines](docs/next/website/src/content/docs/connecting-machines.mdx) for more on source profiles and [the project guidelines](AGENTS.md) for development conventions.

Herdr TUI is based on [Herdr](https://github.com/herdrdev/herdr). It uses [Herdr Core](https://github.com/herdrdev/herdr-core) and incorporates the [Herdr Sidebar fork](https://github.com/king0980692/herdr-sidebar). See the [Apache 2.0 license](LICENSE).
