# LiquiDE

[![Status: experimental](https://img.shields.io/badge/status-experimental-434347?style=flat-square)](docs/index.html)
[![Language: Rust](https://img.shields.io/badge/language-Rust-505057?style=flat-square)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-55555b?style=flat-square)](docs/specs/license.md)
[![GitHub stars](https://img.shields.io/github/stars/supermarsx/liquide?style=flat-square)](https://github.com/supermarsx/liquide/stargazers)

LiquiDE is an experimental desktop environment and remote-display stack written in Rust. It owns its shell, compositor, theme engine, and CPU-rendered desktop pipeline.

[![Download source ZIP](https://img.shields.io/badge/download-source%20ZIP-434347?style=flat-square)](https://github.com/supermarsx/liquide/archive/refs/heads/main.zip)
[![Releases](https://img.shields.io/badge/view-releases-505057?style=flat-square)](https://github.com/supermarsx/liquide/releases)
[![Read the docs](https://img.shields.io/badge/read-documentation-55555b?style=flat-square)](https://supermarsx.github.io/liquide/)

No prebuilt release is published yet. The ZIP contains source, not an installer.

## Quick start

1. [Check build requirements](docs/specs/spec-build.md).
2. Clone the repository: `git clone https://github.com/supermarsx/liquide.git`.
3. [Run a development session](docs/QUICK_START.md). On Windows, the windowed CPU-only option is `liquid-session.exe --cpu-only`.

## What to explore

- **Desktop:** native shell, CSS themes, and built-in tools.
- **Rendering:** CPU compositing, damage tracking, and platform-specific presentation.
- **Remote display:** separate tile transport; local and remote performance are measured separately.
- **Linux:** nested Wayland client rendering is tested; direct display output on real DRM hardware is still being verified.

[Architecture](docs/ARCHITECTURE.md) · [Rendering pipeline](docs/RENDERING_PIPELINE.md) · [Windows latency](docs/INPUT_LATENCY.md) · [Full docs index](docs/README.md)
