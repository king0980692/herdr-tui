# Herdr Stack Sync

`herdr-stack-sync` reconciles one enrolled Mac or Linux machine with the published Herdr stack. It runs as a user service independently of any open TUI. It does not require an SSH session to be open on the viewer or use an AI agent to perform updates.

## Publish and roll out

1. Review changes on the Herdr TUI source checkout. Put minimum agent runtime versions in `scripts/stack-versions.json`. Pi, Pi-Bolt and Claude follow `scripts/stack-tracks.json` instead (see [Harness tracks](#harness-tracks)); their new upstream versions roll out without a Herdr release.
2. Push a `herdr-hc-<date>-<short-sha>` release tag. The release workflow builds platform binaries and publishes the version manifest, reconciler, and installer with their checksums. An unpublished commit or a local Linux build cannot update Mac viewers.
3. The user timers check every 30 minutes while the host is running. Runtime upgrades that do not require stopping a process are applied when possible. Herdr applies on the next automatic check after publication and restarts its presentation server. There is no maintenance-hour gate for Herdr itself. A sleeping or offline host updates after it resumes and its timer runs. Herdr verifies the platform-specific hashes of both the viewer and bridge helper and confirms that the running server is using the new viewer before reporting success. Central Magpie updates and installs from the full mise tool list still wait for 04:00–04:59 in the host's local time. Running agents are not restarted. New agent sessions load updated extensions and runtime binaries.

`hc` is the terminal owner. The reconciler does not upgrade or restart it. Core upgrades need separate validation against live terminal recovery.

## Enroll a host

Verify the dotfiles origin and existing installation first. Enrollment requires Python 3, Git and the host's existing `herdr-update`, mise and agent binaries. It does not automatically bootstrap missing harnesses. Use `--apply --bootstrap-pi-bolt` for an intentional first Pi-Bolt install. Run these commands from a trusted checkout:

```sh
install -m 0755 scripts/stack-sync.py ~/.local/bin/herdr-stack-sync
python3 -I ~/.local/bin/herdr-stack-sync
python3 -I ~/.local/bin/herdr-stack-sync --install-timer
```

Set `--gateway central` only on the machine that serves the shared Magpie instance. On a follower, use `--gateway 3427` for a private SSH relay to the central gateway, or `--gateway 3425` for an existing relay at that port. The timer checks the follower endpoint but does not copy credentials or rewrite model provider settings. Configure each follower's own restricted gateway key via its agent's supported configuration. Do not use a shared admin key. Closing the central machine makes the shared gateway unavailable until its services and tunnels resume.

On macOS, the timer is a LaunchAgent attached to a logged-in user's GUI session. On Linux, it is a systemd user timer; it can continue after logout if the user manager is configured to linger. No root services are installed. Offline and not-yet-enrolled hosts are not managed until enrollment succeeds.

## Conflict policy

- **Dotfiles:** the runner checks Git connectivity and compares the live tree with the incoming change. It only fast-forwards. Diverged commits, overlaps with local files, and damaged repositories are reported instead of reset, stashed, or automatically rebased.
- **Mise:** the committed global file is the shared tool list. If the working copy differs, the full tool install is held. Host-only overrides should live in an ignored `mise/config.local.toml`, not in the shared file. Commit intentional shared changes from one checkout, then let other hosts pull.
- **Extensions:** the runner manages the two named Pi extensions and the Claude statusline script. It adopts missing files or unmodified copies of previously published versions. Modified copies and unrelated symlinks are left alone. It will only add a missing Claude `statusLine` key; it does not merge the entire settings file. Pi and Pi-Bolt use the same default agent directory unless configured otherwise.
- **Runtimes:** pins are minimum approved versions; Pi, Pi-Bolt and Claude may follow upstream (see below). Newer installations are kept; this runner does not downgrade tools or replace an installation owned by another package manager. A version is reported as updated only after the active binary is checked.
- **Magpie:** use the shared gateway for a consistent catalog, account pool and usage view. Only its central instance self-updates through the runner. The runner never transfers sign-ins, API keys, sessions, or account databases.

## Neovim

Two components run after `dotfiles`, and only when it is `ok`:

- **`nvim-plugins`:** vim.pack reads `nvim/nvim-pack-lock.json` only when it first installs a plugin. After that it leaves the checkout wherever it is, so installed plugins drift. The runner reads the *committed* lock (`origin/main`, never the working copy) and moves each installed plugin under `~/.local/share/nvim/site/pack/core/opt/<name>` to the locked rev as a detached checkout, fetching that commit when it is missing.
  - Plugins that are not in the lock, or not installed, are left alone.
  - A checkout is preserved and reported as held if it is a symlink, its `origin` differs from the lock's `src`, it has modified tracked files, or its HEAD is a local commit. The other plugins still move.
  - Build steps such as `cargo build` do not run on checkout. Lock only plugins that need no build step, or rebuild them yourself.
- **`neovim`:** when the shared mise config asks for `neovim = "nightly"`, the runner keeps the installed nightly on the build named by Neovim's rolling `nightly` tag. mise never refreshes an installed nightly itself, which is why hosts ended up on different builds.
  - The tag is read with `git ls-remote` and cached for 3 hours in `upstream.json`, so no GitHub API quota is used.
  - It is compared with the `+g<hash>` in `nvim --version`. On a mismatch, `mise install --force neovim@nightly` runs, after the same 6 GiB disk check, and the new hash is verified.
  - While any `nvim` process is running from that install, the reinstall waits and the component reports `pending`. Replacing the runtime under an open editor would break it, and running editors are never restarted.
  - The tag can move before its archives are uploaded. If a reinstall still produces the old build, that attempt is recorded and the component holds until the tag moves again, instead of downloading every 30 minutes.
  - A fixed version in the shared config, such as `neovim = "0.13.0"`, is left to the shared tool install instead.

vim.pack also rewrites the lock: it appends an entry for every plugin the committed lock leaves out, which makes the dotfiles checkout dirty. When an incoming commit changes the lock, `dotfiles` normally holds on that overlap. It goes ahead instead when the working lock keeps every committed entry byte-for-byte and only adds plugins. In that case it saves a copy in `backups/<time>/nvim/nvim-pack-lock.json`, restores the committed lock, and fast-forwards; vim.pack writes the extra entries again on its next start. Any changed or removed committed entry is treated as your edit, and the sync holds as before. To stop the churn, commit the full lock so every plugin is pinned.

## Harness tracks

`scripts/stack-tracks.json` is published with each release. It names what Pi, Pi-Bolt and Claude follow:

- `"latest"`: the newest upstream version, checked on every timer run. Pi uses `mise latest pi`. Pi-Bolt reads the tag that `https://github.com/opensec-git/Pi-Bolt/releases/latest` redirects to (`pi-bolt-vX.Y.Z` from 1.5.1 on, `bolt-vX.Y.Z` before), without the GitHub API. Downloads try the tag name that matches the version first, then the other one. Claude uses the `latest` dist-tag of `@anthropic-ai/claude-code` on the npm registry. The target is never below the minimum in `stack-versions.json`.
- `"X.Y.Z"`: frozen at that version. Use this to stop a bad upstream release from rolling out, then publish a release.

Mise and Codex are not tracked and keep their minimum pins. A release without the file treats all pins as minimums.

These versions are not kept in `stack-versions.json` because older reconcilers reject any non-numeric value there and could then never replace themselves.

Each host caches what upstream answered in `~/.local/state/herdr-stack/upstream.json` for 3 hours, which keeps every host well inside the unauthenticated GitHub limit of 60 calls an hour. When upstream cannot be reached or answers nonsense, the last cached answer stands. The harness is still brought up to that cached version, but its status is `held` with a `stale:` reason instead of `ok`, so a broken lookup cannot hide behind an old answer. With no answer at all, only that harness is reported as held; nothing is downgraded and other components continue.

New harness versions install on the next timer run, with no maintenance window, like Herdr. Running agents keep their binary; new sessions start the new one. Installs still require 6 GiB free and report success only after the active binary shows the new version. An installed version newer than the target (for example a Claude `next` build) is kept.

### Pi-Bolt installation

Pi-Bolt has one installation per host: `~/.pi-bolt/pi-bolt-<os>-<arch>`, the directory its own installer and `pi-bolt update` use. `~/.local/bin/pi-bolt` points at its `pi`, or at the installer's `pi-bolt-<os>-<arch>.start` script on Linux when one exists.

- When `pi-bolt update` has installed a version at least as new as the one the launcher runs, the sync points the launcher there and downloads nothing.
- Otherwise it downloads the checksummed archive and installs it in that same directory. The build it replaces is kept as `pi-bolt-<os>-<arch>.previous`, as the installer does, so `pi-bolt update --rollback` still works.
- An installation older than the one the launcher runs is never used, so nothing is downgraded.

Earlier reconcilers installed into `~/.pi-bolt/herdr-stack/bolt-vX.Y.Z`, which `pi-bolt update` never updated. Those directories are left alone and can be removed by hand once the launcher no longer points into them.

## Inspect or update now

```sh
python3 -I ~/.local/bin/herdr-stack-sync --status
python3 -I ~/.local/bin/herdr-stack-sync --apply
```

Supply the same `--gateway` option used during enrollment if you want the gateway checked in a manual pass. `--apply` may briefly disconnect viewers. Add `--maintenance` only to also allow central Magpie restarts and full mise installs outside the maintenance window. Copies replaced by the agent sync are backed up in `~/.local/state/herdr-stack/backups/`.

Pause the timer with `systemctl --user disable --now herdr-stack-sync.timer` on Linux or `launchctl bootout gui/$(id -u)/local.herdr-stack-sync` on macOS. Pausing the timer does not stop the TUI, hc, Magpie, or its SSH relays.
