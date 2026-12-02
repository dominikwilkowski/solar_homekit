```
 ██╗  ██╗  ██████╗  ███╗   ███╗ ███████╗ ██╗  ██╗ ██╗ ████████╗
 ██║  ██║ ██╔═══██╗ ████╗ ████║ ██╔════╝ ██║ ██╔╝ ██║ ╚══██╔══╝
 ███████║ ██║   ██║ ██╔████╔██║ █████╗   █████╔╝  ██║    ██║
 ██╔══██║ ██║   ██║ ██║╚██╔╝██║ ██╔══╝   ██╔═██╗  ██║    ██║
 ██║  ██║ ╚██████╔╝ ██║ ╚═╝ ██║ ███████╗ ██║  ██╗ ██║    ██║
 ╚═╝  ╚═╝  ╚═════╝  ╚═╝     ╚═╝ ╚══════╝ ╚═╝  ╚═╝ ╚═╝    ╚═╝
```

> My personal HomeKit bridges, running on a Synology DS224+

Two small daemons for things HomeKit has no accessory for. Each one puts its own bridge on the network.

| Crate                                             | What                                                                                                        |
| ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| [`solar_homekit`](crates/solar_homekit)           | Reports what my Sungrow inverters produce and export, as light sensors that automations can act on.         |
| [`irrigation_homekit`](crates/irrigation_homekit) | Waters the garden zone by zone from one button, through an Eve Aqua and a Gardena water distributor.        |
| [`shared`](crates/shared)                         | What both bridges need: start-up, pairing storage and a single-instance lock.                               |
| `hap-rs`                                          | Vendored fork of [hap-rs](https://github.com/ewilken/hap-rs). Upstream no longer resolves its dependencies. |

## Build

```sh
rustup target add x86_64-unknown-linux-musl
brew install messense/macos-cross-toolchains/x86_64-unknown-linux-musl
```

Cross compiling for the Synology builds every binary in the workspace

```sh
cargo build --release --target x86_64-unknown-linux-musl
```

Checks, all from the root. `hap-rs` is not a workspace member, so none of them touch it.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt
deno fmt
```
