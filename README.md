# Peerless

A fast, native BitTorrent client for Linux, Windows and macOS, written in Rust. The whole protocol is implemented here, with no libtorrent underneath, and the interface is a native egui window, not Electron or a web UI.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshot-dark.png">
  <img alt="Peerless downloading an Arch Linux ISO next to two seeding Debian images and a paused one, with the piece map open" src="docs/screenshot-light.png">
</picture>

## Features

**Getting torrents**
- `.torrent` files and magnet links (hex and base32 hashes)
- Magnet links without trackers: the torrent info is fetched from other peers
- Drag and drop, Ctrl+V to paste a magnet link, and `peerless file.torrent` hands the file to the window that is already open

**Finding peers**
- HTTP and UDP trackers
- Mainline DHT, so trackerless torrents work
- Peer exchange between connected peers
- Port forwarding on your router with NAT-PMP or UPnP, removed again when you quit

**Downloading**
- Rarest pieces first, with deep request pipelining that scales with each peer's speed
- A careful endgame that finishes the last pieces quickly without downloading much twice
- SHA-1 check of every piece before it is written as done
- Pick which files you want in a multi-file torrent
- Fast resume: after a restart it picks up where it left off without rehashing everything

**Connections**
- Protocol encryption (MSE/PE with RC4), preferred by default, or required, or off
- Upload and download speed limits, applied live
- Fair upload slots with an optimistic unchoke every 30 seconds

**The window**
- One list with filters (downloading, seeding, paused), search and sorting
- A details panel with a piece map, files, peers (with client names) and trackers
- Light and dark themes, a desktop notification when a download finishes

## Install

Download the [latest build](https://github.com/x7/peerless/releases/latest).

- **Windows:** unpack `peerless-windows.zip` and run `peerless.exe`.
- **macOS:** unpack `peerless-macos.zip` and move `Peerless.app` to Applications. It runs on Apple silicon and Intel. The app isn't notarized, so macOS will ask you to allow it in Privacy & Security the first time.
- **Linux (x86-64):** unpack `peerless-linux.tar.gz` and run `peerless`, or `install.sh` to add it to your app menu.

### From source

Peerless builds with the Rust toolchain pinned in `rust-toolchain.toml` (rustup picks it up on its own).

```sh
git clone https://github.com/x7/peerless
cd peerless
cargo build --release
./target/release/peerless
```

On Linux, `install.sh` also lets your browser and file manager open `.torrent` files and magnet links with Peerless. On Windows and macOS, drop the file on the window or paste the magnet link.

## Using it

| Key | Action |
| --- | --- |
| Ctrl+O | Open a `.torrent` file |
| Ctrl+V | Add the magnet link on the clipboard |
| Space | Pause or resume the selected torrent |
| Delete | Remove the selected torrent (asks first, and can delete the files too) |
| Up / Down | Move the selection |

Settings, state and the `.torrent` files Peerless keeps live in `~/.local/share/peerless` on Linux, `%LocalAppData%\peerless` on Windows and `~/Library/Application Support/peerless` on macOS. Set `PEERLESS_HOME` to use another folder, for example to run a second, separate copy.

The status bar shows whether your port is open. If it says "not forwarded", hover it to see why: usually the router has UPnP and NAT-PMP turned off, or a VPN or firewall sits in between. Downloads still work either way, but fewer peers can connect to you, so you upload less.

## How it's built

The workspace has two crates:

- `core/` is the engine, with no UI code: bencode, metainfo and magnet parsing, trackers, the peer wire protocol and its extensions, DHT, encryption, port mapping, piece picking, storage and the session that ties it together.
- `app/` is the egui interface on top of it.

## Tests

```sh
cargo test
```

Besides the unit tests, `core/tests/swarm.rs` starts real sessions on localhost with a small tracker. It runs a seeder, a downloader, a magnet-only downloader, a restart halfway through a download and the encryption policies, and compares the files byte for byte. The port mapping tests run against fake NAT-PMP and UPnP routers.

Encryption was also checked against libtorrent 2.1.3, the engine behind qBittorrent and Deluge, in both directions.

To try the engine against the real swarm without the window, there is a small command-line downloader:

```sh
cargo run --release -p peerless-core --example fetch -- <file.torrent|magnet> <dir> [--encryption require]
```

It also takes `--port`, `--peer ip:port` and `--stay` (keep seeding after the download), which is handy for testing against another client.

## Fonts

IBM Plex Sans and IBM Plex Mono, under the SIL Open Font License (see `app/assets/fonts`).
