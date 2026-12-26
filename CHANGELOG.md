# Changelog

## 2.0.0 - 2026-12-26

A rewrite in Rust with native AppKit. For earlier versions see the
[React Native repository](https://github.com/taing-jingsong/pastey/blob/main/CHANGELOG.md).

### Added

- Formatting (RTF and HTML) and copied files are kept. ⇧Enter gives plain text.
- Search inside images, and filters by type and source app.
- Export and import of the whole history.
- The list shows the whole history, not only the newest 100 clips.

### Changed

- The history window no longer takes the focus from the app you are using.
- Limits on age and number apply after each copy, not only at launch.
- Excluded apps are checked before the clipboard is read.
- Needs macOS 13 (was 11).

### Fixed

- Deleting an image clip deletes its file at once.
- Moving through the list with the preview open shows the selected clip, not the one after it.
