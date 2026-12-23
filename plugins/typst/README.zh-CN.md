# Typst Live Preview

[English](README.md) · 简体中文

打开以 UTF-8 编码保存的 `.typ` 文件，选择分栏显示，即可在源文件旁查看排版效果。
也可以将未命名文档的语言设为 Typst。预览会随编辑更新，无需先保存。
如果 `#let title =` 这样的语句还没写完，Winc 可以保留上一次编译成功的页面，并显示错误位置。

插件清单要求 Winc 版本为 `>=0.3.602`。无需启动 Winc 即可运行自检。

若预览无法启动，请检查插件文件夹中是否有 `.winc-bin/winc-typst`（Windows 上为 `winc-typst.exe`）。
如需自行编译，请参阅[在本机编译](#在本机编译)。

## 所需程序

可执行文件已包含 Typst 0.15.1 和内置字体，无需安装 Typst 命令行工具。
插件不会下载程序、软件包或字体。请在运行插件的计算机上编译。

| 平台 | 编译工具 | 中文字体（按优先顺序排列） |
| --- | --- | --- |
| macOS | 依次执行 `xcode-select --install` 和 `brew install rust` | PingFang SC、Hiragino Sans GB、Songti SC |
| Windows | 安装 Visual Studio 生成工具并选择使用 C++ 的桌面开发工作负载，然后依次执行 `winget install Rustlang.Rustup` 和 `rustup default stable-msvc` | Microsoft YaHei、SimSun、DengXian |
| Linux | 在 Debian 或 Ubuntu 上执行 `sudo apt install build-essential`，然后使用 [rustup](https://rustup.rs/) 安装稳定版 Rust | Noto Sans CJK SC、Source Han Sans SC、WenQuanYi Micro Hei |

## 字体和纸张

预览正文时，插件先使用 Libertinus Serif，缺少的字符依次采用上表中已安装的字体，最后由 Typst 自动选择其他字体。
如果文档通过 `#set text(font: ...)` 指定了字体，则优先采用文档设置。
要在不同计算机上保持一致的换行位置，请安装相同的字体。
如果 Winc 提示缺少字体，请安装上表中适用于本机的任一字体并重启插件。
在 Debian 或 Ubuntu 上，可执行 `sudo apt install fonts-noto-cjk` 安装 Noto Sans CJK SC。

默认纸张为 A4。使用 `#set page("us-letter")` 可改为美式信纸，使用 `#set page("a4")` 可恢复为 A4。
Typst 读取系统日期和本地时区，日期与数字的显示格式由文档控制。以下示例将文档语言设为中文。

```typst
#set page("a4")
#set text(lang: "zh")

= 城市交通月报
本月，地铁与公交的换乘时间缩短了。数据来自 Winc 2026。
```

## 在本机编译

请在 `winc-plugins` 仓库的根目录中执行适用于本机的命令，Cargo 工作区位于该目录。
请将可执行文件放在允许运行程序的磁盘上，并将 `report.typ` 换成本地文档的路径。

### macOS 和 Linux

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

### 自检结果

Winc 会将界面语言传给插件。命令行自检按顺序读取 `LC_ALL`、`LC_MESSAGES` 和 `LANG`。
如果前两项未设置，可设置 `LANG=zh_CN.UTF-8` 以显示简体中文。

自检会编译文档，将首页各分块与整页渲染结果进行比较，再启动新的插件进程，核对排版、文本和位图响应。
平均分块耗时包含首页边缘不足整块的部分。像素比较结果列出不同的像素总数，以及其中位于内部分块边缘的像素数。
堆内存峰值统计直接自检期间 Rust 分配的堆内存。映射到内存的字体文件计入渲染进程的内存限额，不计入 Rust 堆内存。

## 使用项目文件

- 请允许插件启动随附的可执行文件并访问工作区文件。每个正在使用的快照都由单独的进程渲染。
- 请将引用的文件、数据和图片放在源文件所在目录或其子目录下。插件通过 Winc 读取文件。
  对于已打开且正在同步的文件，插件使用编辑器中的文本。未命名文档没有项目目录，暂不支持 SSH 远程文档。
- 请将所需软件包另行安装到 Typst 的本地数据目录或缓存目录。缺少指定版本时，预览会显示诊断信息。
  编译器消息保留 Typst 原文。仅修改被引用的文件不会触发重新排版。
- Winc 负责缩放、文本选择、查找和打开链接。插件提供文本、字符簇位置、网址和页内跳转目标。
  跳转到源文件时，光标可能落在对应代码片段的开头。自动生成的内容、软件包代码和空白区域可能没有对应的源码位置。

## 已知限制

- 请在 Winc 中编辑并保存源文件。实时预览为只读，暂不支持导出带标注的 PDF。
- 最多同步 64 个源文件缓冲区，每个不超过 16 MiB，合计不超过 64 MiB。
  每次编译最多额外读取 128 次文件，每次不超过 16 MiB，合计不超过 32 MiB。
  最多同时保留 4 个快照，Winc 需要及时释放旧快照。
- 渲染引擎一次只处理一个操作。每个渲染进程的 Rust 堆内存与字体映射合计不得超过 384 MiB。
  排版限时 30 秒，分块和图层请求限时 5 秒，导航限时 1 秒。超出限制后，请重新打开预览以生成新快照。
- 每份文档最多 4,096 页。按请求的缩放比例计算，每页图片合计不得超过 1,600 万像素。
  通过文件传输的分块最大为 512 × 512 像素，需要在私有临时目录中提供空文件。内联分块最大为 256 × 256 像素。
  页面含有嵌入图片或 SVG 响应过大时，需改为请求位图。经过变换或裁剪的边缘可能与整页渲染结果略有差异。
- 每页最多提供 256 KiB 文本、65,536 个字形和 4,096 个链接。单次响应上限为 512 KiB，超出时按文本段拆分。
  单个文本段过大时，可能无法获取选区位置。阅读顺序和换行位置根据排版坐标与源码位置确定。
  文字方向混排、框架重叠、裁剪和复杂分栏可能影响复制与选择。
