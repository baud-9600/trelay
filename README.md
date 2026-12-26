# trelay

[![Open Weights Endorsed](https://kongeskog.github.io/boycott-claude/badges/open-weights-endorsed.svg)](https://kongeskog.github.io/boycott-claude/) [![Built Without Claude](https://kongeskog.github.io/boycott-claude/badges/no-claude.svg)](https://kongeskog.github.io/boycott-claude/)

An unofficial, portable command-line client for [TypeRelay](https://typerelay.com/)
snippet libraries. It reads the same local SQLite libraries as the TypeRelay
desktop app and TUI, expands snippets, and synchronizes through the TypeRelay
protocol 6 API, including self-hosted or third-party servers that implement it.

`trelay` is not affiliated with TypeRelay. The storage and sync code is reused
from the upstream AGPL-3.0 `typerelay-client` crate.

## Platform support

| Feature | macOS | Windows | FreeBSD / OpenBSD / NetBSD | Linux |
| --- | --- | --- | --- | --- |
| `list`, `search`, `show`, `expand`, `filter` | yes | yes | yes | yes |
| `copy`, `paste` (system clipboard) | `pbcopy` | native | `wl-clipboard`/`xclip`/`xsel`/`pbcopy` | `wl-clipboard`/`xclip`/`xsel` |
| `connect`, `enroll`, `sync`, `disconnect` | yes | yes | yes | yes |
| `import`, `export`, `validate` | yes | yes | yes | yes |
| `run` (global keyboard expansion) | yes | yes | no — use `filter` | no — use `filter` |
| `daemon` (background expansion + sync) | yes | yes | sync only | sync only |

The binary is plain Rust and does not depend on the TypeRelay desktop app. On
BSD there is no portable system-wide keyboard hook; `trelay filter` expands
abbreviations in a stream, and `trelay expand`/`copy` work in shell aliases.

## Build

Rust 1.90 or newer is required. The upstream client is pinned to tag
`202611291` and is not vendored:

```sh
git clone https://github.com/baud-9600/trelay.git
cd trelay
make upstream
cargo test --bin trelay
cargo build --release
```

`make upstream` clones the pinned TypeRelay source into `upstream/`. The release
binary is `target/release/trelay`.

## Prebuilt binaries

Tagged releases publish archives for macOS arm64/x86_64, Windows x64, Linux
x64 and FreeBSD x64 on the
[releases page](https://github.com/baud-9600/trelay/releases). Each archive
contains the `trelay` binary plus the README and license, and every release
has a `SHA256SUMS` file. A push to `main` that changes `version` in `Cargo.toml`
creates the matching `v<version>` tag and starts the release workflow.

The macOS binaries are ad-hoc signed, not notarized. If Gatekeeper quarantines
a downloaded archive:

```sh
xattr -d com.apple.quarantine trelay
```

The Windows archive uses the static C runtime and needs no redistributable.

## Local libraries

`trelay` uses the normal TypeRelay configuration directory:

| Platform | Root |
| --- | --- |
| macOS | `~/Library/Application Support/TypeRelay` |
| Windows | `%LOCALAPPDATA%\TypeRelay` |
| Linux / BSD | `$XDG_CONFIG_HOME/typerelay` or `~/.config/typerelay` |

Override it with `--root DIR` or `TRELAY_CONFIG_DIR`. The SQLite database is
`<root>/snippets/typerelay.sqlite`; the trigger prefix comes from
`<root>/settings.yml`.

```sh
trelay list
trelay search invoice
trelay show email
trelay expand email | pbcopy        # print raw text
trelay copy email                   # copy to the system clipboard
trelay paste                        # print the system clipboard
printf 'Hi ;email\n' | trelay filter
```

`filter` replaces `prefix + abbreviation` followed by a space, tab or newline,
and consumes that delimiter, matching the keyboard engine. Duplicate
abbreviations are never expanded.

## Global expansion

```sh
trelay run
```

`run` watches the keyboard and expands `;abbreviation` followed by Space or
Enter in the frontmost application.

- **macOS:** grant the terminal running `trelay` both **Accessibility** and
  **Input Monitoring** in System Settings → Privacy & Security. Use
  `trelay doctor --open` to open both panes.
- **Windows:** no permission prompt is needed. A normally running `trelay`
  cannot inject into elevated applications.
- The prefix and snippets reload while `run` is active.
- Snippets with prompted template fields are inserted as their raw template
  text; `trelay` has no field dialog.
- The inserted text goes through the clipboard, which is restored afterwards
  when it was text and unchanged.

## Daemon mode

```sh
trelay daemon start       # background expansion and sync every 15 minutes
trelay daemon status
trelay daemon logs
trelay daemon stop
```

`daemon start --sync-interval 300` changes the sync interval in seconds; `0`
disables periodic sync. The daemon writes `run/trelay.log` and `run/trelay.pid`
under the configuration root, survives the terminal closing, and reloads
snippets and the prefix like `trelay run`.

On Windows the daemon adds a notification-area icon: double-click it to open
the log, right-click for **Open log** and **Exit**.

The ports install the service files:

- **macOS:** `/opt/local/share/trelay/de.asdfghasdfgh.trelay.plist`. Copy it to
  `~/Library/LaunchAgents/` and bootstrap it to start at login. `trelay daemon
  start` detects the installed plist and uses `launchctl`.
- **FreeBSD:** `/usr/local/etc/rc.d/trelay`. Set `trelay_user` and
  `trelay_root` in `/etc/rc.conf`, then enable and start the service.
- **OpenBSD:** `packaging/openbsd/rc.d/trelay` in this repository is the
  template for an OpenBSD port; set `trelay_user` via `rcctl`.

On macOS the detached daemon inherits the TCC permissions of the terminal that
started it. The LaunchAgent runs `trelay` directly, so grant the binary itself
Accessibility and Input Monitoring. On BSD and Linux the daemon runs in
sync-only mode.

## Sync

`trelay` speaks the TypeRelay protocol 6 sync API:

```sh
trelay connect --server https://app.typerelay.com
trelay connect --server https://typerelay.example.com --no-browser
trelay connect --proxy http://proxy.example.com:3128
trelay enroll "Personal"
trelay sync
trelay disconnect
```

`--no-browser` prints the OAuth URL instead of opening a browser; use it on BSD
and on servers without a desktop session. The server must support protocol 6.
Hosted US and EU servers are available with `--region us` and `--region eu`.

On Windows the HTTP client uses Schannel and the configured system proxy, so a
browser that can reach the server through a corporate proxy should also work
from `trelay`. If `connect` still fails with a connection reset during the
token exchange, pass the proxy explicitly with `--proxy` or set `HTTPS_PROXY`.
`trelay doctor` prints the proxy variables and the resolved server addresses.

Imports and exports use the same formats as TypeRelay:

```sh
trelay import yaml snippets.yml --name "Imported"
trelay import bundle library.typerelay.zip --name "Imported"
trelay export "Imported" exported.yml
trelay export "Imported" exported.typerelay.zip
```

## Doctor

```sh
trelay doctor
trelay doctor --open   # macOS permission panes
```

It reports the root, database counts, trigger collisions, sync credentials,
clipboard backend and expansion permissions.

## Limitations

- Sync compatibility is limited to protocol 6; older servers are rejected by
  the upstream client.
- Global expansion is implemented for macOS and Windows only. BSD and Linux
  use `filter`, `expand` and `copy`.
- Prompted templates and rich-text actions are not rendered interactively.
- The keyboard engines target the characters produced by the active keyboard
  layout; abbreviations are matched case-insensitively for ASCII letters.

## License

AGPL-3.0-only. The upstream TypeRelay client and core are also AGPL-3.0.
