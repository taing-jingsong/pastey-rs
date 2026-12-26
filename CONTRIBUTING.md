# Contributing

Thanks for helping. For anything larger than a small fix, please open an issue first, so we can agree
on the approach before you spend time on it.

## Build and test

You need macOS 13 or later, Rust 1.89 or later, and the Xcode Command Line Tools.

```sh
scripts/bundle-macos.sh --run    # build, sign and start "Pastey Dev"
```

"Pastey Dev" has its own preferences, shortcut (⌃⌥V) and data folder
(`~/Library/Application Support/Pastey Dev`), so it can run next to an installed Pastey.

Before opening a pull request, run what CI runs:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests never show a window or touch your clipboard. To see what a change looks like,
`PASTEY_SNAPSHOTS=<folder> cargo test --test ui` saves pictures of every window.

Without an Apple Development certificate the app is signed ad hoc. It works, but macOS forgets the
Accessibility permission on every build.

## Release

Set the version in `Cargo.toml`, describe the changes in `CHANGELOG.md`, and push a tag such as
`v2.0.1`. GitHub builds the download and makes a draft release. Try it, then publish the draft.

## Where things are

| File | What it does |
| :--- | :--- |
| `src/app.rs` | Menu bar item and history window |
| `src/row.rs`, `src/preview.rs`, `src/prefs.rs` | A line of the list, the preview, Preferences |
| `src/clipboard.rs` | Watches and writes the clipboard, and decides what may be saved |
| `src/store.rs` | SQLite history: search, limits, upgrades, export and import |
| `src/ocr.rs` | Reads the words in images, on a background thread |
| `src/system.rs` | Global shortcut, simulated ⌘V, launch at login |
| `src/settings.rs` | Preferences |
| `src/color.rs` | Recognises colour values |

## Ground rules

- No network access, telemetry or analytics.
- Check every privacy rule before reading what was copied, and never log it.
- Never hold a `RefCell` borrow while calling AppKit: it can call back into the app.
- A change to the database needs a new version in `store.rs` and a test that upgrades an old one.
