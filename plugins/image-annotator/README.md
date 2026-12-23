# PNG Image Editor

English · [简体中文](README.zh-CN.md)

Use **Open With** to switch between Winc’s image preview and PNG Image Editor for a PNG file.
Draw on a separate layer while you work.

**Save merges the annotations into the PNG.** Use **Save As** with a new filename to keep the
original. You can still move or erase annotations after saving in the same session. When you reopen
the saved PNG, the annotations are part of the image and can no longer be edited separately.

## Requirements

Winc needs version 1 document views, annotation tools and staged saves. These features are still
in development. The version in `plugin.json` alone does not guarantee support.

The plugin runs as the native program `.winc-bin/winc-image-annotator` (`.exe` on Windows) in the
plugin folder. It needs no Python or other packages. To build it, run `cargo build --release` and
copy `winc-image-annotator` from `target/release` into `.winc-bin`.

## Text boxes

The plugin tries the following installed fonts in order. It uses one font for the entire box so
Chinese and English share a baseline. It wraps Chinese without spaces and keeps full-width commas
and full stops with the preceding character.

| Platform | Font order |
| -------- | ---------- |
| macOS | PingFang SC, Hiragino Sans GB, Songti SC |
| Windows | Microsoft YaHei, SimSun, DengXian |
| Linux | Noto Sans CJK SC, Source Han Sans SC, WenQuanYi Micro Hei |

If no Chinese font is found, install one from the table and restart Winc. The built-in font can still
display basic English. If no font covers the text, change the unsupported characters.
If the text does not fit, enlarge the box or reduce the font size before trying again.

## Drawing and saving

- Use the pen, highlighter, line, arrow, rectangle, ellipse or text tool. Set the colour and
  stroke width in Winc. Lines and arrows have separate tools.
- Select annotations to move them. The eraser removes a whole annotation, including both parts
  of an arrow. It leaves the underlying image intact.
- **Undo** and **Redo** step through your edits. **Revert** reloads the file and clears the
  history only after the image loads successfully.
- Winc supplies temporary files for tiles and saves. Winc writes the destination and handles SSH
  transfers. The plugin requests no general file access.

## Limits

- Only static PNGs with up to 8 bits per channel are supported. Saving applies the orientation
  and writes an 8-bit RGBA PNG at full resolution. It preserves DPI and the embedded ICC profile.
  Other metadata, including EXIF and PNG text chunks, is discarded.
- Each image can contain up to 16,777,216 pixels, with at most 32,768 pixels per side and 256 MiB
  on disk. Up to eight views share 33,554,432 resident pixels. Chunk counts and sizes are limited.
  Winc can impose lower limits.
- Each view allows 2,048 annotations, 4,096 points per stroke and 10,000 characters per text box.
  Drawing complexity is limited. Undo retains up to 256 changes within an estimated 12 MiB per view.
- Line breaks, font metrics and pen pressure can differ from Winc’s preview. Winc handles text
  input and selection in the box. PNG pixels have no searchable text layer. There is no OCR.

## Local check

Run `.winc-bin/winc-image-annotator --selftest example.png`. Replace `example.png` with a static PNG. The check measures rendering time and peak memory where available.
It starts a separate process over standard input and output to check both tile formats, editing,
staged saving and revert. It works on a temporary copy and leaves the original unchanged.
