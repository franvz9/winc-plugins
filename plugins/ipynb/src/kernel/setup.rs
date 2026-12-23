//! 插件在 Python 内核中运行的程序，用于设置中文文本的显示。

/// 设置 `matplotlib` 字体和 `pandas` 表格宽度的 Python 源码。
pub const PYTHON: &str = r#"import sys


def configure_fonts():
    import matplotlib as mpl

    families = ("family", "sans-serif", "serif", "monospace", "cursive", "fantasy")
    for family in families:
        name = "font." + family
        if mpl.rcParams[name] != mpl.rcParamsDefault[name]:
            return

    from matplotlib import font_manager

    candidates = {
        "darwin": ("PingFang SC", "Hiragino Sans GB", "Songti SC"),
        "win32": ("Microsoft YaHei", "SimSun", "DengXian"),
        "linux": ("Noto Sans CJK SC", "Source Han Sans SC", "WenQuanYi Micro Hei"),
    }
    available = {font.name for font in font_manager.fontManager.ttflist}
    for family in candidates.get(sys.platform, ()):
        if family not in available:
            continue
        try:
            path = font_manager.findfont(family, fallback_to_default=False)
            font = font_manager.get_font(path)
        except (OSError, RuntimeError, ValueError):
            continue
        if not font.get_char_index(ord("汉")):
            continue
        mpl.rcParams["font.sans-serif"] = [family, *mpl.rcParams["font.sans-serif"]]
        if not font.get_char_index(0x2212):
            mpl.rcParams["axes.unicode_minus"] = False
        return


def configure_tables():
    if "pandas" not in sys.modules:
        import pandas as pd

        pd.set_option("display.unicode.east_asian_width", True)


if __name__ == "__main__":
    for configure in (configure_fonts, configure_tables):
        try:
            configure()
        except ImportError:
            pass
"#;

/// 读回来等于 `text` 的 Python 字符串字面量。
fn literal(text: &str) -> String {
    let mut out = String::from("'");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// 内核执行的代码，在独立的命名空间中运行设置程序。
pub fn code() -> String {
    format!("exec({}, {{'__name__': '__main__'}})", literal(PYTHON))
}
