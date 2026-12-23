# Typst Live Preview

English · [简体中文](README.zh-CN.md)

Open a UTF-8 `.typ` file and choose **Split** to see the typeset pages beside the source.
An untitled document set to Typst also works. The preview follows unsaved edits. If a line
such as `#let title =` is incomplete, Winc can show the error beside the last successful preview.

The manifest requires Winc `>=0.3.602`. You can run the self-test without Winc.

If the preview does not start, check that `.winc-bin/winc-typst` (`winc-typst.exe` on Windows)
exists in the plugin folder. To build it yourself, follow the
[local build steps](#build-a-local-copy).

## Requirements

The executable includes Typst 0.15.1 and its embedded fonts. You do not need the Typst CLI.
The plugin never downloads programs, packages or fonts. Build it on the computer that will run it.

| Platform | Build tools | Chinese fonts in order of preference |
| --- | --- | --- |
| macOS | Run `xcode-select --install`, then `brew install rust` | PingFang SC, Hiragino Sans GB, Songti SC |
| Windows | Install Visual Studio Build Tools with Desktop development with C++, then run `winget install Rustlang.Rustup` and `rustup default stable-msvc` | Microsoft YaHei, SimSun, DengXian |
| Linux | On Debian or Ubuntu run `sudo apt install build-essential`, then install stable Rust with [rustup](https://rustup.rs/) | Noto Sans CJK SC, Source Han Sans SC, WenQuanYi Micro Hei |

## Fonts and paper

For ordinary text the preview tries Libertinus Serif, then the installed families listed above,
then Typst's own fallback fonts. An explicit `#set text(font: ...)` takes precedence. Keep the same
fonts on computers that need matching line breaks. If Winc reports a missing font, install one
from the table and restart the plugin. On Debian or Ubuntu, `sudo apt install fonts-noto-cjk`
provides Noto Sans CJK SC.

A4 is the default. Use `#set page("us-letter")` for Letter or `#set page("a4")` for A4.
Typst reads the system date and local time zone. The document controls how dates and numbers
appear. This example sets the document language to Chinese.

```typst
#set page("a4")
#set text(lang: "zh")

= 城市交通月报
本月，地铁与公交的换乘时间缩短了。数据来自 Winc 2026。
```

## Build a local copy

Run the commands for your platform in the root of the `winc-plugins` repository, which holds the
Cargo workspace. Keep the executable on a volume that permits execution. Replace `report.typ` with
a local document.

### macOS and Linux

```sh
cargo build --release --locked -p winc-typst
mkdir -p plugins/typst/.winc-bin
install -m 755 target/release/winc-typst plugins/typst/.winc-bin/
plugins/typst/.winc-bin/winc-typst --selftest report.typ
```

### Windows PowerShell

```powershell
cargo build --release --locked -p winc-typst
New-Item -ItemType Directory -Force plugins/typst/.winc-bin
Copy-Item target/release/winc-typst.exe plugins/typst/.winc-bin/
.\plugins\typst\.winc-bin\winc-typst.exe --selftest report.typ
```

### Self-test results

Winc passes the interface language to the plugin. For the command line, the self-test checks
`LC_ALL`, `LC_MESSAGES`, then `LANG`. Set `LANG=zh_CN.UTF-8` for Simplified Chinese if the other two
are unset.

The self-test compiles the file, compares first-page tiles with a full-page render and checks
layout, text and bitmap replies from a fresh plugin process. Tile time is the mean across all
first-page tiles, including partial tiles. The comparison counts differing pixels and reports
how many touch internal tile edges. Peak heap measures Rust allocations during the direct
check. Memory-mapped font files count towards the worker limit but are outside the Rust heap.

## Working with a project

- Allow the packaged process and workspace file access. The plugin runs a separate copy of its
  executable to render each active snapshot.
- Keep includes, data and images under the source file's directory. The plugin requests files
  from Winc and uses synchronised text for open buffers it follows. Untitled documents have
  no project directory. SSH documents are unsupported.
- Install packages separately in Typst's local data or cache directories. Missing versions
  produce diagnostics. Compiler messages keep Typst's wording. Editing an included file alone
  does not trigger a new layout.
- Winc handles zoom, selection, Find and opening links. The plugin supplies text, cluster
  positions, URLs and page destinations. A source jump can land at the start of a Typst span.
  Generated content, package code and blank areas can have no source destination.

## Known limits

- Edit and save the source in Winc. The live preview is read-only and cannot export annotated PDFs.
- The plugin tracks up to 64 source buffers, each at most 16 MiB and together at most 64 MiB.
  Each compile allows 128 further file loads, up to 16 MiB each and 32 MiB in total.
  Winc must release obsolete snapshots. Up to four snapshots can remain mounted.
- One engine operation runs at a time. Each renderer has a 384 MiB budget for Rust heap and
  mapped font data. Layout has 30 seconds, tile and layer requests five seconds and navigation
  one second. If a renderer exceeds its budget, reopen the preview to rebuild the snapshot.
- A document can have up to 4,096 pages. Each page allows 16 million image pixels at the
  requested scale. File tiles are at most 512 × 512 pixels and need an empty file in a private
  temporary directory. Inline tiles are at most 256 × 256 pixels. Embedded images and oversized
  SVG responses need a raster request. Transformed or clipped edges can differ slightly from a
  full-page render.
- A page can provide 256 KiB of text, 65,536 glyphs and 4,096 links. Replies split at run
  boundaries to fit 512 KiB. A larger single run can prevent selection geometry from loading.
  Reading order and line breaks come from positioned text and source spans. Mixed directions,
  overlapping frames, clipping and complex columns can affect copying and selection.
