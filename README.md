# Pastey

A private clipboard manager for the macOS menu bar, written in Rust with native AppKit.
Replaces the React Native version (1.x). Needs macOS 13 or later.

```sh
scripts/bundle-macos.sh --run    # build, sign and start "Pastey Dev"
scripts/bundle-macos.sh --release  # the real app, in target/macos-release/
cargo test                       # never shows a window or touches your clipboard
cargo clippy --all-targets -- -D warnings
```

"Pastey Dev" has its own preferences, shortcut (⌃⌥V) and data folder
(`~/Library/Application Support/Pastey Dev`), so it can run next to the installed Pastey.

## Keys and menus

- **Enter** or click: copy the original (formatting, files, image). **⇧Enter** or ⇧click: plain text,
  file paths, or the words in an image.
- **⌘1–⌘9**: the first nine clips. **Esc**: close the preview, then the window.
- The filter button shows only one type of clip, one app, or both.
- Images are searchable by the words in them, read on this Mac with Apple's Vision.
- The menu bar icon's right-click menu, or Preferences > History, exports everything to one unencrypted `.pastey` file, and imports it.

A 1.x database is upgraded when first opened, after a copy to `pastey-1.x-backup.db`.

`PASTEY_SNAPSHOTS=<folder> cargo test --test ui` saves pictures of every window.
