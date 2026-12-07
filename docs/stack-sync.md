# Herdr Stack Sync

`herdr-stack-sync` reconciles one enrolled Mac or Linux machine with the published Herdr stack. It runs as a user service independently of any open TUI. It does not require an SSH session to be open on the viewer or use an AI agent to perform updates.

## Publish and roll out

1. Review changes on the Herdr TUI source checkout. Put approved agent runtime versions in `scripts/stack-versions.json`.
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
- **Runtimes:** pins are minimum approved versions. Newer installations are kept; this runner does not downgrade tools or replace an installation owned by another package manager. A version is reported as updated only after the active binary is checked.
- **Magpie:** use the shared gateway for a consistent catalog, account pool and usage view. Only its central instance self-updates through the runner. The runner never transfers sign-ins, API keys, sessions, or account databases.

## Inspect or update now

```sh
python3 -I ~/.local/bin/herdr-stack-sync --status
python3 -I ~/.local/bin/herdr-stack-sync --apply
```

Supply the same `--gateway` option used during enrollment if you want the gateway checked in a manual pass. `--apply` may briefly disconnect viewers. Add `--maintenance` only to also allow central Magpie restarts and full mise installs outside the maintenance window. Copies replaced by the agent sync are backed up in `~/.local/state/herdr-stack/backups/`.

Pause the timer with `systemctl --user disable --now herdr-stack-sync.timer` on Linux or `launchctl bootout gui/$(id -u)/local.herdr-stack-sync` on macOS. Pausing the timer does not stop the TUI, hc, Magpie, or its SSH relays.
