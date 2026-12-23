# Winc Official Plugins

Official plugins for [Winc](https://github.com/DEEIX-AI/Winc). Declarative plugins add run
buttons, build and test commands, problem matching and project tools for popular languages and
toolchains. Code plugins open notebooks, PDF files, images and Typst previews, and chat with
coding agents such as Claude Code and Codex.

The plugins call the tools you already have, such as compilers, package managers, `git` and
`curl`. They never download or install anything themselves, except Agent, which downloads the
program of an agent you connect and checks it against its checksum. Each plugin folder has a
`README.md` that lists the programs it needs and how to install them on macOS, Linux and
Windows.

[中文说明](#中文说明)

## Install

Use a Winc build that supports the [v1 plugin layout](https://github.com/DEEIX-AI/winc-registry/blob/main/docs/plugins/README.md).

1. In Winc, open **Settings > Plugins > Browse**.
2. Find the plugin you need and choose **Install**.
3. Enable the installed plugin and approve the programs it asks to start.

Winc installs the version listed in its official catalog and checks updates against that
catalog. Installing this source repository directly from a Git URL follows its default
branch and bypasses the catalog’s pinned versions and lifecycle notices. Use direct Git, ZIP
or folder installation when testing plugin source changes.

## Plugins

### Languages

| Plugin                  | Id                 | What it adds                                                        |
| ----------------------- | ------------------ | ------------------------------------------------------------------- |
| C & C++                 | `winc.c-cpp`       | Compile, run and check files, sanitizers, compiler errors, snippets |
| Dart & Flutter          | `winc.dart`        | Run, test, analyze and format Dart, run, test and build Flutter     |
| Elixir                  | `winc.elixir`      | Run scripts, Mix compile, test and run, Phoenix server              |
| Erlang                  | `winc.erlang`      | Run escripts, rebar3 compile, tests and shell                       |
| Fortran                 | `winc.fortran`     | Compile and run with gfortran, fpm build, run and test              |
| Go                      | `winc.go`          | Run, test at cursor, build, vet, generate, snippets                 |
| Haskell                 | `winc.haskell`     | Run with runghc, Cabal and Stack build, run and test                |
| Java                    | `winc.java`        | Run source files, javac checks, JShell, snippets                    |
| JavaScript & TypeScript | `winc.javascript`  | Run JS and TS, scripts, tests, ESLint, Prettier, snippets           |
| Julia                   | `winc.julia`       | Run files and projects, instantiate, run tests                      |
| Kotlin                  | `winc.kotlin`      | Compile and run files, run Kotlin scripts                           |
| Lua                     | `winc.lua`         | Run with Lua or LuaJIT, LuaRocks make                               |
| Nim                     | `winc.nim`         | Compile and run, nimble build and test                              |
| OCaml                   | `winc.ocaml`       | Run with the toplevel, dune build, exec, test and format            |
| Perl                    | `winc.perl`        | Run scripts, syntax check, prove                                    |
| PHP                     | `winc.php`         | Run files, built-in server, Composer, PHPUnit                       |
| Python                  | `winc.python`      | Run, test at cursor, Ruff, mypy, venv, uv, Poetry, snippets         |
| R                       | `winc.r`           | Run scripts, R console, renv restore, R Markdown                    |
| Ruby                    | `winc.ruby`        | Run files, Bundler, Rake tasks and tests                            |
| Rust                    | `winc.rust`        | Cargo run, test at cursor, Clippy, check, doc, snippets             |
| Scala                   | `winc.scala`       | Run with Scala CLI, format with Scalafmt, sbt compile, run and test |
| Shell Scripts           | `winc.shell`       | Run sh, bash, zsh and PowerShell scripts, ShellCheck                |
| Swift                   | `winc.swift`       | Run files, Swift package build, run and test                        |
| Zig                     | `winc.zig`         | Run files, zig build, run, test and format                          |
| .NET                    | `winc.dotnet`      | Run, build, test, publish and watch C#, F# and VB projects, run C# files |
| MPI                     | `winc.mpi`         | Compile with mpicc or mpicxx, run with mpirun or mpiexec            |

### Runtimes and build tools

| Plugin | Id            | What it adds                                         |
| ------ | ------------- | ---------------------------------------------------- |
| Bazel  | `winc.bazel`  | Build, test and run targets with bazelisk or bazel   |
| Bun    | `winc.bun`    | Run files, bun test, install and package scripts     |
| CMake  | `winc.cmake`  | Configure, presets, build, test, install and run     |
| Deno   | `winc.deno`   | Run files, test, tasks, check, lint and fmt          |
| Gradle | `winc.gradle` | Build, test and run with the Gradle Wrapper or gradle |
| Make   | `winc.make`   | Build, targets, clean and test                       |
| Maven  | `winc.maven`  | Build, test and package with the Maven Wrapper or mvn |
| Meson  | `winc.meson`  | Set up, compile, test and list targets               |

### Tools

| Plugin          | Id                     | What it adds                                                   |
| --------------- | ---------------------- | -------------------------------------------------------------- |
| Docker          | `winc.docker`          | Build, check and run images, Compose, containers, snippets     |
| GitHub          | `winc.github`          | Publish, open pages, permalinks, pull requests, gists          |
| GitLab          | `winc.gitlab`          | Publish, open pages, permalinks, merge requests, snippets      |
| Kubernetes      | `winc.kubernetes`      | Apply, diff and delete manifests, logs, contexts, snippets     |
| LaTeX           | `winc.latex`           | Build PDF with latexmk, rebuild on save, clean                 |
| Markdown Export | `winc.markdown-export` | Export Markdown to HTML, PDF and Word with pandoc              |
| Terraform       | `winc.terraform`       | Init, validate, plan, apply, format, workspaces, OpenTofu      |

### Documents

These are code plugins and need Winc 0.3.602 or later. Winc downloads each plugin's program for
your system when it installs the plugin. Running notebook cells also needs a Jupyter kernel, such as
Python 3 with `ipykernel`. Agent needs `curl` and `tar`, and Node.js for agents that run through
`npx`.

| Plugin             | Id                     | What it adds                                                  |
| ------------------ | ---------------------- | ------------------------------------------------------------- |
| PNG Image Editor   | `winc.image-annotator` | Draw and write on PNG images, merged into the image on save   |
| ipynb Notebook     | `winc.ipynb`           | Open, edit and run notebooks with a local Jupyter kernel      |
| Better PDF         | `winc.pdfium`          | Read, search and annotate PDF files                           |
| SQLite Viewer      | `winc.sqlite-viewer`   | Browse tables, views and structure of SQLite files, read-only |
| Typst Live Preview | `winc.typst`           | Preview Typst pages beside the source                         |
| Agent              | `winc.agent`           | Chat with coding agents over ACP and review their changes     |

Every plugin puts its main actions, such as run, build, test and check, on the plugin toolbar
under the tabs. The bar only shows the buttons that apply to the current file and project. Every
command is also in the menus and the command palette, and language plugins keep `ctrl+alt+n` for
running the current file. Project commands appear only when the project has the matching files,
for example `Cargo.toml` or `pom.xml`.

## Repository layout

```text
winc-plugins/
├── plugins/
│   ├── python/
│   │   ├── plugin.json
│   │   ├── README.md
│   │   ├── LICENSE
│   │   ├── CHANGELOG.md
│   │   ├── locales/
│   │   └── icons/
│   └── rust/
```

Each plugin lives in `plugins/<directory>/` with its own manifest, `README.md`, license and version. Translated READMEs and changelogs are optional. Icons used by a plugin are kept in its own `icons/` folder.

Run `python3 scripts/validate.py` to check the official plugins. The check focuses on required files, manifest structure and referenced files. It does not establish that a plugin is safe or its license is valid.

Run `winc plugin check .` from the repository root to check all plugins with Winc’s runtime
validation, or `winc plugin check plugins/python` to check one plugin. To create a ZIP for a
single plugin, use `winc plugin pack plugins/python`.

## License

[MIT](LICENSE)

## 中文说明

[Winc](https://github.com/DEEIX-AI/Winc) 的官方插件。声明式插件为常用语言和工具链提供运行按钮、
构建与测试命令、问题定位和项目工具。代码插件用于打开笔记本、PDF 文件、图片和 Typst 预览，以及与 Claude Code、Codex 等编程智能体对话。

插件只调用本机已有的程序，例如编译器、包管理器、`git` 和 `curl`，自身不会下载或安装任何内容。智能体插件除外：它会下载您连接的智能体程序，并按校验值检查。

每个插件目录中的 `README.md` 列出它需要的程序，以及在 macOS、Linux 和 Windows 上的安装方法。
插件介绍翻译和更新日志可按需提供。运行 `python3 scripts/validate.py` 可检查必要文件、清单结构和引用文件，检查通过不代表插件安全或许可证授权有效。

### 安装

请使用支持 [v1 插件规范](https://github.com/DEEIX-AI/winc-registry/blob/main/docs/plugins/README.zh-CN.md) 的 Winc 版本。

1. 在 Winc 中打开「设置 → 插件 → 浏览」。
2. 找到需要的插件并选择「安装」。
3. 启用插件，并批准它申请启动的程序。

Winc 按官方插件列表中的版本安装和检查更新，并提示插件弃用、下架或封禁。
测试源码时可从 Git、ZIP 或本地文件夹安装。从 Git 安装的插件跟随仓库默认分支更新，不接收官方列表的状态提示。

在仓库根目录运行 `winc plugin check .`，可使用 Winc 的运行时校验检查全部插件，
也可运行 `winc plugin check plugins/python` 检查单个插件。
使用 `winc plugin pack plugins/python` 可打包单个插件。

文档插件是代码插件，需要 Winc 0.3.602 或更高版本。安装时 Winc 会下载适用于本机的插件程序，运行笔记本单元格还需要 Jupyter 内核，
例如装有 `ipykernel` 的 Python 3。智能体插件需要 `curl` 和 `tar`，通过 `npx` 运行的智能体还需要 Node.js。

### 插件

语言插件、运行时与构建工具、其他工具和文档插件共 47 个，列表见上文英文部分的四张表。每个插件把运行、构建、
测试、检查等主要操作放在标签下方的插件栏中，插件栏只显示适用于当前文件和项目的按钮。全部命令也都在
菜单和命令面板中，语言插件仍保留运行当前文件的 `ctrl+alt+n` 快捷键。项目命令只在项目含有对应文件时
出现，例如 `Cargo.toml` 或 `pom.xml`。

### 许可证

[MIT](LICENSE)
