# Changelog

All notable changes to Sequoia will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

This changelog covers the whole workspace (all `sequoia-*` crates are versioned
in lockstep via `workspace.package.version`). Breaking changes to the public
API may appear in `0.x` releases; from `1.0.0` they require a major bump.

## [Unreleased]

### Added
- `CHANGELOG.md` (this file) and `ROADMAP.md` — see the roadmap for the
  agreed process: every PR touching the public API gets a changelog entry.

### Changed
- Dependencies: bumped `arboard` from 3.6.1 to 3.7.0.

## [0.1.7]

### Added
- **Reactive core** (`sequoia-reactive`): fine-grained signals with no Virtual
  DOM — updating one row of a 3 000-row list costs ~0.01 ms of reactive work.
- **Retained view tree** (`sequoia-view`, `sequoia-layout`): rows, columns,
  grids, docks, forms, tables, tabs, overlays and scrolling.
- **GPU rendering** (`sequoia-render`, `sequoia-render-ash`): wgpu backend
  targeting Metal, Vulkan, DX12 and OpenGL, plus typed shaders
  (`sequoia-shader`, `sequoia-shader-wgsl`), offscreen targets, blur, masks
  and reusable effect chains.
- **Experimental `.seq` declarative loader** (`sequoia-seq`,
  `sequoia-seq-macros`) with an accompanying LSP server (`sequoia-seq-lsp`).
  The Rust API remains the supported path.
- **Desktop feature set**: IME input (`sequoia-input`), accessibility
  metadata, hotkeys (`sequoia-hotkey`), animations (`sequoia-animation`),
  async work (`sequoia-async`), multi-window support and headless PNG export
  (`sequoia-export`).
- **Styling & text**: stylesheet layer (`sequoia-style`), text engine
  (`sequoia-text`), asset pipeline (`sequoia-assets`), dock layout
  (`sequoia-dock`), live preview (`sequoia-preview`).
- **Test harness** (`sequoia-test`): 122 integration tests.
- **Docs & tooling**: mdBook documentation + Svelte website published to
  GitHub Pages; CI (fmt / clippy / test, MSRV 1.89, perf bench) on Windows.
- Unified facade crate `sequoia-ui` re-exporting the workspace API.

[Unreleased]: https://github.com/nurt-studio/Sequoia-UI/compare/v0.1.7...HEAD
[0.1.7]: https://github.com/nurt-studio/Sequoia-UI/releases/tag/v0.1.7
