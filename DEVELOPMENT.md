# Wist development layout

## Application source

- `src/main.rs` is the desktop application entry point and coordinates Tao windows, WebView instances, IPC messages, tabs, downloads, settings, and overlays.
- `src/vault.rs` contains password-vault storage and cryptographic handling.
- `src/passwords.rs` owns password-manager state, password capture/fill, and the password window handlers.
- `src/tab.rs` owns the tab model and its WebView-facing convenience methods.
- `src/webview.rs` creates, initializes, and restores browser-tab WebViews.
- src/storage.rs owns persistent browser data, bookmarks, downloads, and data-directory handling.
- src/url_utils.rs contains URL classification, address-bar search conversion, and download filename helpers.
- `src/pages/ui.html` is the main browser window: toolbar, tabs, bookmarks, layout editor, and browser-side state rendering.
- `src/pages/start.html` is the start page.
- `src/pages/settings.html` is the settings window.
- `src/pages/overlay.html` contains the floating panels (history, bookmarks, music, and password prompts).
- `src/pages/downloads.html` and `src/pages/passwords.html` are the dedicated downloads and password views.
- `src/scripts/` contains JavaScript injected into mini-app WebViews or used by password flows. Keep each script beside the feature that owns it and include it from Rust with `include_str!`.

## Build and release

- Run `cargo fmt --all` before committing Rust changes.
- Validate with `cargo check --release` and `cargo build --release`.
- All Cargo build artifacts, including release executables, are written outside the source tree to `C:\wist_build\target\release\wist.exe` via `.cargo/config.toml`.
- Copy the verified release executable to `C:\wist_build\release\wist.exe` only after a successful build. Never build or stage release executables under `C:\MYPROJECT\wist`.

## Permanent Windows process identity rules

These rules are intentional and must not be changed during routine builds, version bumps, or releases:

- The application executable name stays `wist.exe`; keep the release output path and filename stable.
- The Windows executable identity stays `Wist`: `ProductName=Wist`, `FileDescription=Wist browser`, `InternalName=wist`, and `OriginalFilename=wist.exe`.
- WebView2 must be created by Wist's own process and retain the Wist owner identity. Do not rename the executable or introduce a different WebView host name.
- Keep the shared Wist WebView2 user-data directory stable at `%LOCALAPPDATA%\Wist\WebView2`.
- Do not hard-code process IDs or parent-process IDs. They are runtime values and are expected to change on every launch.
- The package/build version is expected to change between releases. It must not be used as the stable application identity or as a process-grouping key.
- Preserve WebView2's multi-process architecture and parent-child process tree. Do not attempt to merge Browser, Renderer, GPU, Network, or Utility processes into one PID, and do not weaken process isolation to alter Task Manager presentation.
- Verify grouping in Task Manager's Processes view after a release. The Details view is expected to show individual PIDs.

Any change to these identity rules requires an explicit request from the project owner.

## Local artifacts

- `archive/backups/` stores manual source snapshots; do not compile from this folder.
- `archive/screenshots/` stores UI captures from previous layout checks.
- `dist/` contains packaged installers; `installer/` contains installer scripts and resources; `site/` contains the public website.

## Change boundaries

Keep visual layout rules in the main UI stylesheet and preserve the deliberate final override section at the end of `src/pages/ui.html`. Those last rules intentionally resolve layout-mode differences; do not delete repeated selectors unless their declarations are identical. Keep browser state and window lifecycle in Rust, and keep page interactions in the HTML/JavaScript that owns the corresponding page.
