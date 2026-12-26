<div align="center">
  <img src="docs/logo.png" alt="" width="96" height="96">
  <h1>Pastey</h1>
  <p>A fast, private clipboard manager for the macOS menu bar, written in Rust with native AppKit.</p>

[![CI](https://github.com/taing-jingsong/pastey-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/taing-jingsong/pastey-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

  <img src="docs/screenshot.png" alt="The Pastey history window, a search field above a list of copied text, colours, files and images, with the preview window next to it" width="720">
</div>

Pastey remembers what you copy, and gives it back with a shortcut. Everything stays on your Mac.
This is a rewrite of the [React Native version](https://github.com/taing-jingsong/pastey), and opens
its history.

## Features

- **Text, images and files**, with their formatting. Paste the original, or plain text only.
- **Search everything**, including the words inside images, read on your Mac with Apple's Vision.
- **Filter** by type or by the app you copied from.
- **Paste without leaving the keyboard**: ⌘1 to ⌘9 choose a clip, and auto-paste puts it straight
  into the app you were using.
- **Preview** long text and images next to the list.
- **Colour swatches** for hex, `rgb()` and `hsl()` values.
- **Pin** what you need often. The rest expires by age and number.
- **Export and import** the whole history as one file.
- **Private**: no network use at all. Copies from password managers are skipped.

## Install

Needs macOS 13 or later, on Apple silicon or Intel.

1. Download the `.dmg` from the
   [latest release](https://github.com/taing-jingsong/pastey-rs/releases/latest), open it, and drag
   **Pastey** to Applications.
2. Open Pastey. macOS says it cannot verify the app, because it is not notarized: that needs a paid
   Apple developer account. Click **Done**.
3. Go to System Settings > Privacy & Security, scroll down, and click **Open Anyway**.

Pastey then appears in the menu bar. Press ⌘⇧V to open it.

GitHub builds each release from the public code. To check that a download is that build, run
`gh attestation verify Pastey-<version>.dmg --repo taing-jingsong/pastey-rs`.

**After an update**, auto-paste needs its permission again: remove Pastey from System Settings >
Privacy & Security > Accessibility, and add it back.

### Build it yourself

With [Rust](https://rustup.rs) 1.89 or later and the Xcode Command Line Tools
(`xcode-select --install`):

```sh
git clone https://github.com/taing-jingsong/pastey-rs.git
cd pastey-rs
scripts/bundle-macos.sh --release
ditto target/macos-release/Pastey.app /Applications/Pastey.app
open /Applications/Pastey.app
```

**Coming from Pastey 1.x?** Quit it first and keep a copy of
`~/Library/Application Support/Pastey`. Your history and settings carry over. If you use auto-paste,
remove Pastey from System Settings > Privacy & Security > Accessibility and add it again.

## Use

| Key | Action |
| :--- | :--- |
| ⌘⇧V | Show or hide the history, in any app |
| ↑ ↓ | Select a clip |
| Enter, or click | Copy the original: formatting, files or image |
| ⇧Enter, or ⇧click | Copy plain text, file paths, or the words in an image |
| ⌘1 to ⌘9 | Copy one of the first nine clips |
| Esc | Close the preview, then the window |
| ⌘, | Preferences |

Right-click a clip to pin, preview or delete it. Right-click the menu bar icon for Preferences,
export and import.

**Auto-paste** is off by default. Turn it on in Preferences > General, and allow Pastey under
System Settings > Privacy & Security > Accessibility.

## Privacy

Pastey never uses the network. History is in `~/Library/Application Support/Pastey`, in a folder only
your user account can open. **It is not encrypted**, and neither are exports.

Copies are skipped when the app marks them as [concealed, transient or
auto-generated](http://nspasteboard.org), as password managers do, or when the app is on the list in
Preferences > Privacy.

To remove everything, quit Pastey, delete the app, and run:

```sh
rm -r ~/Library/Application\ Support/Pastey
defaults delete com.pastey.app
```

## Known limits

- Auto-paste presses the physical V key, so it does not work on layouts such as Dvorak.
- Files are saved as links, so a file cannot be pasted after it is moved or deleted.
- Not tried on a real Intel Mac yet.

## Contributing

Bug reports and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Please report
security problems [privately](SECURITY.md).

## License

[MIT](LICENSE)
