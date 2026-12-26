# Pastey

A private clipboard manager for the macOS menu bar, written in Rust with native AppKit.
Replaces the React Native version (1.x). Needs macOS 13 or later.

```sh
scripts/bundle-macos.sh --run    # build, sign and start "Pastey Dev"
cargo test                       # never shows a window or touches your clipboard
cargo clippy --all-targets -- -D warnings
```

"Pastey Dev" has its own preferences, shortcut (⌃⌥V) and data folder
(`~/Library/Application Support/Pastey Dev`), so it can run next to the installed Pastey.

`PASTEY_SNAPSHOTS=<folder> cargo test --test ui` saves pictures of every window.
