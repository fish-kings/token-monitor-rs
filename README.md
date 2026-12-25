# Token Monitor (Rust + GPUI Kit)

A Rust rewrite of [Token Monitor](https://github.com/Javis603/token-monitor)
built with [GPUI Kit 1.0](https://gpui-kit.com). See
[docs/PORTING_PLAN.md](docs/PORTING_PLAN.md) for scope and milestones.

## Run

```sh
cargo run
```

The toolchain is pinned to Rust 1.100 in `rust-toolchain.toml`: GPUI 0.3
uses standard-library APIs that are not stable on older compilers.

Usage comes from the `tokscale` scanner. The app looks for it in this order:
`TOKSCALE_BIN`, the copy shipped inside the packaged app, an installed
upstream Token Monitor app bundle, `PATH`, then its own cache. If there is
none it downloads the pinned build. Tracked tools, the All Time start date, the
refresh interval, `deviceId`, `showToolIcons` and the Home layout
(`homeModuleOrder`, `hiddenHomeModules`, `homeModuleCounts`) are read from the
upstream app's `settings.json` when present.

### Package for macOS

```sh
scripts/package-macos.sh
```

This makes `target/package/Token Monitor RS.app` and a DMG, with the tokscale
build pinned in `crates/tm-collector/vendor/tokscale.json` inside. With
Xcode and an Apple Development certificate (a free Apple ID is enough) the app
is signed with it and includes the desktop widget; without a certificate it is
signed ad hoc and has no widget. `--no-widget` leaves it out. Not notarized. See
[native/macos/README.md](native/macos/README.md) and `--help`.

### Demo mode

Set `TOKEN_MONITOR_DEMO=1` to skip scanner discovery and show the built-in
demo data (usage, sessions, projects and Trends history) even when `tokscale`
is installed:

```sh
TOKEN_MONITOR_DEMO=1 cargo run
```

## Layout

| Path | Contents |
|---|---|
| `crates/tm-core` | Client catalog, Tokscale report normalization, formatting |
| `crates/tm-collector` | Scanner discovery and windowed scans (`cargo run -p tm-collector --example collect`) |
| `src/` | The GPUI desktop app |
| `assets/icons` | Icons copied from upstream (MIT, see `assets/UPSTREAM_LICENSE`) |

## Verifying the UI

GPUI Kit's driver takes screenshots through the offscreen renderer, so it
needs no screen-recording permission:

```sh
cargo build --features driver
printf 'click id:period-tab-1\nscreenshot /tmp/month.png\nquit\n' \
  | GPUI_KIT_DRIVER=stdin ./target/debug/token-monitor
```
