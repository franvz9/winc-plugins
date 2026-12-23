# ipynb Notebook

English · [简体中文](README.zh-CN.md)

Open a workspace `.ipynb` file to read, edit and run a UTF-8 nbformat 4 notebook. Winc starts the plugin when you open the first notebook. Reading and editing do not start a kernel.

## Requirements

| Program   | Platform | Used for                                    |
| --------- | -------- | ------------------------------------------- |
| `python3` | All      | The default kernel                          |

Install Python, then run `python3 -m pip install ipykernel` with the `python3` that Winc finds on
`PATH`. Other kernels work when their kernelspec is installed. If you use a virtual environment,
start Winc from a shell where it is active. For SSH workspaces, kernels run on the computer
running Winc.

After you turn the plugin on, approve its command and its access to workspace files. Open a
notebook, or use **Open With** to switch between the notebook page and the text editor.

## Work with a notebook

- Type directly in code and raw cells. Use **Edit** and **Preview** for Markdown. Winc handles undo and redo in the editor. Finish composing text with your input method before saving or closing the tab.
- On supported versions of Winc, double-click a Markdown cell to edit it.
- Use the current cell’s toolbar to move, insert or delete cells. Older versions of Winc
  put these actions in **More**. Undo a deletion before the next structural edit.
  Changing type asks for confirmation if it would remove output, an execution count or attachments.
  Append cells with **+ Code** or **+ Markdown** at the end.
- The ▶ button queues one cell. **Run and advance** selects the next cell immediately and adds
  a code cell at the end if needed. Shift+Enter and Cmd+Enter (Ctrl+Enter outside macOS) also
  advance. Winc can focus the next editor or reveal a Markdown preview. On older versions,
  click the editor to move the caret. Submitting Markdown returns to preview.
- Code prompts show the execution count, [ ] for unrun cells or [*] while queued or running.
  The card border marks the current cell. Saving after an edit during execution keeps the new code
  alongside the previous code’s output. Rerun to bring them into line.
- **Run all** queues every code cell except those running or waiting. Cells that have already
  finished run again. If a cell fails, the queue stops. Use **Show cell** to find the failure.
  Waiting cells keep their earlier results after a failure, **Interrupt** or **Restart**.
  **Restart** also clears variables and disconnects live widgets.
- Select the kernel name to choose another local kernel for this tab. The file’s kernel
  metadata stays intact. SSH notebooks run locally without automatic access to remote files.
- Answer prompts below the running cell’s output. The page shows your reply unless it is a
  password. Only output produced by the kernel is saved, including any reply your code prints.
- Use Winc’s **Save**, **Save As** and discard controls. A conflicting write leaves edits pending. Unchanged file ranges keep their original bytes. Save after execution finishes to include the final outputs.
- Winc displays Markdown, LaTeX, ANSI text and errors, images, SVG, simple HTML tables, supported Plotly and Vega-Lite charts, frame animations and live ipywidgets. Hold Shift and use the mouse wheel to scroll a wide table sideways.

**Only run code you trust.** A kernel has your account’s permissions. The browser button for saved HTML shows escaped source with scripts blocked. For HTML produced by a live execution, the button opens the actual page, which can run scripts and load external resources. Opening a notebook alone never launches the browser.

## Chinese text and figures

Winc uses installed fonts to lay out Chinese and English together. Choose a code font with Chinese glyphs. The plugin sends pandas HTML tables as individual cells. For printed tables it enables East Asian width when it imports pandas in a fresh Python kernel.

At Python kernel start and restart, the plugin checks for optional matplotlib and pandas installations. With the default matplotlib font families, it tries the following fonts in order. The change affects only that kernel. You can set your own font in a cell.

| System | Font order |
| --- | --- |
| macOS | PingFang SC, Hiragino Sans GB, Songti SC |
| Windows | Microsoft YaHei, SimSun, DengXian |
| Linux | Noto Sans CJK SC, Source Han Sans SC, WenQuanYi Micro Hei |

If labels appear as boxes, install a listed font, restart the kernel and rerun the plotting cell. Existing images keep their original lettering.

## Limits and recovery

- Winc limits reads and writes to **16 MiB**, including chunked transfers. An oversized file opens with an error and cannot be saved from that tab. Clear large outputs or split the notebook in Jupyter before reopening it. If a run takes the file over the limit, clear large outputs before saving. For invalid JSON, open the file as text and repair the syntax or restore a backup.
- On supported versions, scrolling near the end loads more cells until the page is full.
  Use **Previous**, **Next** or **Go to cell** to change pages.
- Tall outputs scroll inside the cell. On supported versions, output ending in stdout or stderr
  follows new lines. Scroll up to pause following and return to the bottom to resume.
  Charts, tables and errors open at the top.
  Some saved media starts collapsed. Text over 2,000 lines or the page budget shows the last
  40 lines. Older versions fold after 40 lines. **Show all** expands retained text within page
  limits. **More** offers **Copy output** for all retained plain text, including folded lines.
- Source over 100,000 characters or containing unsupported controls is protected from truncated edits. Use the text editor for those cells. Preview limits leave stored outputs intact.
- Each live stream keeps up to 32,768 characters, dropping earlier lines first. Only retained
  results are saved. Execution retains up to 128 outputs and 12 MiB per cell, with 16 MiB
  shared across live collectors. Winc limits bitmaps to 3,000,000 bytes and 16 million pixels,
  SVG to 2 MiB and animations to 500 frames.
- Live widgets require their kernel. Saved widget state is not replayed. Unsupported or
  oversized outputs can show a fallback or a limit notice.
