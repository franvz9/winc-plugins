//! 把简单的 HTML 转成表格和 Markdown。

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::markup::{Child, Id, Tree, collapse_space, parse};
use crate::nodes::{Table, TableCell};

const CELL_INLINE: [&str; 34] = [
    "a", "abbr", "b", "bdi", "bdo", "big", "br", "cite", "code", "del", "dfn", "div", "em", "font",
    "i", "ins", "kbd", "mark", "nobr", "p", "q", "s", "samp", "small", "span", "strike", "strong",
    "sub", "sup", "time", "tt", "u", "var", "wbr",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern is valid")
}

static TEXT_ALIGN: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)text-align\s*:\s*([a-z-]+)"));
static CSS_COMMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)/\*.*?\*/"));
static CSS_RULE: LazyLock<Regex> = LazyLock::new(|| regex(r"([^{}]*)\{([^{}]*)\}"));
static ID_SELECTOR: LazyLock<Regex> = LazyLock::new(|| regex(r"^#([\w-]+)$"));

fn align_of(name: &str) -> Option<&'static str> {
    match name {
        "left" | "start" => Some("left"),
        "right" | "end" => Some("right"),
        "center" => Some("center"),
        _ => None,
    }
}

fn inline_only(tree: &Tree, id: Id) -> bool {
    tree.descendants(id).into_iter().all(|child| {
        let tag = tree.get(child).tag.as_str();
        CELL_INLINE.contains(&tag) && !tree.has_handler(child)
    })
}

/// 只用 id 作选择器的规则中的 `text-align`，按 id 索引。
fn id_aligns(css: &str) -> HashMap<String, &'static str> {
    let mut aligns = HashMap::new();
    let css = CSS_COMMENT.replace_all(css, "");
    for rule in CSS_RULE.captures_iter(&css) {
        let Some(align) = TEXT_ALIGN
            .captures(&rule[2])
            .and_then(|m| align_of(&m[1].to_lowercase()))
        else {
            continue;
        };
        for selector in rule[1].split(',') {
            if let Some(found) = ID_SELECTOR.captures(selector.trim()) {
                aligns.insert(found[1].to_owned(), align);
            }
        }
    }
    aligns
}

fn own_align(tree: &Tree, id: Id, ids: &HashMap<String, &'static str>) -> Option<String> {
    if let Some(m) = TEXT_ALIGN.captures(tree.attr(id, "style"))
        && let Some(align) = align_of(&m[1].to_lowercase())
    {
        return Some(align.to_owned());
    }
    if let Some(align) = align_of(&tree.attr(id, "align").trim().to_lowercase()) {
        return Some(align.to_owned());
    }
    ids.get(tree.attr(id, "id")).map(|a| (*a).to_owned())
}

fn span(tree: &Tree, id: Id, name: &str) -> Option<i64> {
    let value = tree.attr(id, name).trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok().filter(|n| *n > 1)
}

fn row(
    tree: &Tree,
    tr: Id,
    inherited: Option<&str>,
    ids: &HashMap<String, &'static str>,
) -> Option<Vec<TableCell>> {
    if tree.has_handler(tr) {
        return None;
    }
    let row_align = own_align(tree, tr, ids).or_else(|| inherited.map(str::to_owned));
    let mut cells = Vec::new();
    for child in &tree.get(tr).children {
        match child {
            Child::Text(t) => {
                if !t.trim().is_empty() {
                    return None;
                }
            }
            Child::Element(e) => {
                let tag = tree.get(*e).tag.as_str();
                if (tag != "td" && tag != "th") || tree.has_handler(*e) || !inline_only(tree, *e) {
                    return None;
                }
                cells.push(TableCell {
                    text: tree.flat_text(*e, "\n"),
                    header: (tag == "th").then_some(true),
                    colspan: span(tree, *e, "colspan"),
                    rowspan: span(tree, *e, "rowspan"),
                    align: own_align(tree, *e, ids).or_else(|| row_align.clone()),
                });
            }
        }
    }
    Some(cells)
}

fn rows(
    tree: &Tree,
    section: Id,
    inherited: Option<&str>,
    ids: &HashMap<String, &'static str>,
) -> Option<Vec<Vec<TableCell>>> {
    let mut rows = Vec::new();
    for child in &tree.get(section).children {
        match child {
            Child::Text(t) => {
                if !t.trim().is_empty() {
                    return None;
                }
            }
            Child::Element(e) => {
                if tree.get(*e).tag != "tr" {
                    return None;
                }
                let cells = row(tree, *e, inherited, ids)?;
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
        }
    }
    Some(rows)
}

struct Scan {
    css: Vec<String>,
    found: Option<Id>,
    notes: Vec<String>,
}

fn scan(tree: &Tree, element: Id, state: &mut Scan) -> bool {
    for child in &tree.get(element).children {
        match child {
            Child::Text(t) => {
                if !t.trim().is_empty() {
                    return false;
                }
            }
            Child::Element(e) => {
                let tag = tree.get(*e).tag.as_str();
                if tag == "style" {
                    let mut css = String::new();
                    for c in &tree.get(*e).children {
                        if let Child::Text(t) = c {
                            css.push_str(t);
                        }
                    }
                    state.css.push(css);
                } else if tag == "div" && !tree.has_handler(*e) {
                    if !scan(tree, *e, state) {
                        return false;
                    }
                } else if tag == "table" && state.found.is_none() && !tree.has_handler(*e) {
                    state.found = Some(*e);
                } else if tag == "p"
                    && state.found.is_some()
                    && state.notes.is_empty()
                    && inline_only(tree, *e)
                {
                    state.notes.push(tree.flat_text(*e, "\n"));
                } else {
                    return false;
                }
            }
        }
    }
    true
}

/// 把只含一个表格的 HTML 转成 `Table`。
///
/// 表格周围只允许包裹它的 `<div>`、`<style>`，以及它后面一个只含文本的 `<p>`，例如 pandas 表格的行
/// 数和列数。这段说明和表格自带的 `<caption>` 合成标题。单元格中的行内格式转成文本。对齐取自
/// `style` 中的 `text-align`、`align` 属性和样式表中的 id 选择器，单元格继承所在行和分区的对齐。其
/// 他内容、嵌套表格和事件处理属性返回 `None`。
pub fn html_to_table(html: &str) -> Option<Table> {
    let tree = parse(html);
    let mut state = Scan {
        css: Vec::new(),
        found: None,
        notes: Vec::new(),
    };
    if !scan(&tree, tree.root(), &mut state) {
        return None;
    }
    let table = state.found?;
    let ids = id_aligns(&state.css.join("\n"));
    let mut head: Vec<Vec<TableCell>> = Vec::new();
    let mut body: Vec<Vec<TableCell>> = Vec::new();
    let mut captions: Vec<String> = Vec::new();
    for child in &tree.get(table).children {
        let id = match child {
            Child::Text(t) => {
                if !t.trim().is_empty() {
                    return None;
                }
                continue;
            }
            Child::Element(e) => *e,
        };
        let tag = tree.get(id).tag.as_str();
        match tag {
            "caption" => {
                if !inline_only(&tree, id) {
                    return None;
                }
                captions.push(tree.flat_text(id, "\n"));
            }
            "colgroup" | "col" => {}
            "tr" => {
                let cells = row(&tree, id, None, &ids)?;
                if !cells.is_empty() {
                    body.push(cells);
                }
            }
            "thead" | "tbody" | "tfoot" if !tree.has_handler(id) => {
                let section = own_align(&tree, id, &ids);
                let found = rows(&tree, id, section.as_deref(), &ids)?;
                if tag == "thead" {
                    head.extend(found);
                } else {
                    body.extend(found);
                }
            }
            _ => return None,
        }
    }
    if head.is_empty() && body.len() > 1 && body[0].iter().all(|c| c.header == Some(true)) {
        head.push(body.remove(0));
    }
    if head.is_empty() && body.is_empty() {
        return None;
    }
    let caption: Vec<String> = captions
        .into_iter()
        .chain(state.notes)
        .filter(|t| !t.is_empty())
        .collect();
    let caption = caption.join("\n");
    Some(Table {
        head,
        body,
        caption: (!caption.is_empty()).then_some(caption),
    })
}

const MD_TAGS: [&str; 24] = [
    "a",
    "b",
    "blockquote",
    "br",
    "code",
    "div",
    "em",
    "font",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "li",
    "ol",
    "p",
    "pre",
    "span",
    "strong",
    "ul",
];
const MD_BLOCK: [&str; 14] = [
    "blockquote",
    "div",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "li",
    "ol",
    "p",
    "pre",
    "ul",
];

static CONTROL_AND_SPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"[\x00-\x20]+"));
static MD_ESCAPE: LazyLock<Regex> = LazyLock::new(|| regex(r"([\\`*_\[\]<>$~|&#])"));
static LINE_START: LazyLock<Regex> = LazyLock::new(|| regex(r"^(?:([-+=])|(\d{1,9})[.)])"));
static LINE_SPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t]+"));

fn scheme_text(value: &str) -> String {
    CONTROL_AND_SPACE.replace_all(value, "").to_lowercase()
}

fn markdown_safe(tree: &Tree) -> bool {
    for id in tree.descendants(tree.root()) {
        let element = tree.get(id);
        if !MD_TAGS.contains(&element.tag.as_str()) || tree.has_handler(id) {
            return false;
        }
        for (_, value) in &element.attrs {
            let scheme = scheme_text(value);
            if scheme.starts_with("javascript:") || scheme.starts_with("vbscript:") {
                return false;
            }
        }
        if element.tag == "a" && scheme_text(tree.attr(id, "href")).starts_with("data:") {
            return false;
        }
        if element.tag == "img" {
            let src = tree.attr(id, "src").trim().to_lowercase();
            if !(src.starts_with("data:image/")
                || src.starts_with("http://")
                || src.starts_with("https://"))
            {
                return false;
            }
        }
    }
    true
}

fn escape(text: &str) -> String {
    MD_ESCAPE.replace_all(text, "\\$1").into_owned()
}

/// 转义会在行首开启列表、标题下划线或编号列表的字符。
fn escape_line_start(line: &str) -> String {
    let Some(found) = LINE_START.captures(line) else {
        return line.to_owned();
    };
    if found.get(1).is_some() {
        return format!("\\{line}");
    }
    let end = found.get(2).map_or(0, |m| m.end());
    format!("{}\\{}", &line[..end], &line[end..])
}

/// 整理一段行内 Markdown。去掉行周围的空白和空行，各行用反斜杠换行连接。
fn finish_inline(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| LINE_SPACE.replace_all(line, " ").trim().to_owned())
        .filter(|line| !line.is_empty())
        .map(|line| escape_line_start(&line))
        .collect();
    lines.join("\\\n")
}

fn url(value: &str) -> String {
    let mut value = value.trim().to_owned();
    if value.to_lowercase().starts_with("data:") {
        value = value.split_whitespace().collect();
    }
    for (c, code) in [
        (" ", "%20"),
        ("(", "%28"),
        (")", "%29"),
        ("<", "%3C"),
        (">", "%3E"),
    ] {
        value = value.replace(c, code);
    }
    value
}

fn fence(text: &str, c: char, minimum: usize) -> String {
    let mut longest = 0;
    let mut run = 0;
    for ch in text.chars() {
        if ch == c {
            run += 1;
            longest = longest.max(run + 1);
        } else {
            run = 0;
        }
    }
    c.to_string().repeat(minimum.max(longest))
}

fn code_span(text: &str) -> String {
    let text = collapse_space(text);
    if text.trim().is_empty() {
        return text;
    }
    let fence = fence(&text, '`', 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// 给文本加上强调标记，两端的空白移到标记之外。
fn wrap(marker: &str, inner: &str) -> String {
    let core = inner.trim_matches([' ', '\n']);
    if core.is_empty() {
        return inner.to_owned();
    }
    let start = inner.len() - inner.trim_start_matches([' ', '\n']).len();
    let end = start + core.len();
    format!("{}{marker}{core}{marker}{}", &inner[..start], &inner[end..])
}

/// `<pre>` 的文本，保留其中的空白。`<br>` 是换行。
fn raw_text(tree: &Tree, id: Id, out: &mut String) {
    for child in &tree.get(id).children {
        match child {
            Child::Text(t) => out.push_str(t),
            Child::Element(e) => {
                if tree.get(*e).tag == "br" {
                    out.push('\n');
                } else {
                    raw_text(tree, *e, out);
                }
            }
        }
    }
}

struct Writer<'a>(&'a Tree);

impl Writer<'_> {
    fn blocks(&self, nodes: &[Child]) -> Vec<String> {
        let mut out = Vec::new();
        let mut inline = String::new();
        let flush = |out: &mut Vec<String>, inline: &mut String| {
            let text = finish_inline(inline);
            inline.clear();
            if !text.is_empty() {
                out.push(text);
            }
        };
        for node in nodes {
            match node {
                Child::Element(e) if MD_BLOCK.contains(&self.0.get(*e).tag.as_str()) => {
                    flush(&mut out, &mut inline);
                    out.extend(self.block(*e));
                }
                other => inline.push_str(&self.inline(other)),
            }
        }
        flush(&mut out, &mut inline);
        out
    }

    fn block(&self, id: Id) -> Vec<String> {
        let tree = self.0;
        let tag = tree.get(id).tag.as_str();
        match tag {
            "p" | "div" | "li" => self.blocks(&tree.get(id).children),
            "hr" => vec!["---".to_owned()],
            "pre" => vec![self.pre(id)],
            "ul" | "ol" => {
                let text = self.list(id);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                }
            }
            "blockquote" => {
                let inner = self.blocks(&tree.get(id).children).join("\n\n");
                if inner.is_empty() {
                    return Vec::new();
                }
                let quoted: Vec<String> = inner
                    .split('\n')
                    .map(|line| {
                        if line.is_empty() {
                            ">".to_owned()
                        } else {
                            format!("> {line}")
                        }
                    })
                    .collect();
                vec![quoted.join("\n")]
            }
            _ => {
                let text = finish_inline(&self.inline_children(id).replace('\n', " "));
                let level = tag[1..].parse::<usize>().unwrap_or(1);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![format!("{} {text}", "#".repeat(level))]
                }
            }
        }
    }

    fn pre(&self, id: Id) -> String {
        let mut text = String::new();
        raw_text(self.0, id, &mut text);
        if let Some(rest) = text.strip_prefix("\r\n") {
            text = rest.to_owned();
        } else if let Some(rest) = text.strip_prefix('\n') {
            text = rest.to_owned();
        }
        let text = text.trim_end_matches('\n');
        let mut language = String::new();
        for child in &self.0.get(id).children {
            if let Child::Element(e) = child
                && self.0.get(*e).tag == "code"
            {
                for name in self.0.attr(*e, "class").split_whitespace() {
                    if let Some(rest) = name
                        .strip_prefix("language-")
                        .or_else(|| name.strip_prefix("lang-"))
                    {
                        language = rest.to_owned();
                    }
                }
                break;
            }
        }
        let fence = fence(text, '`', 3);
        format!("{fence}{language}\n{text}\n{fence}")
    }

    fn list(&self, id: Id) -> String {
        let tree = self.0;
        let ordered = tree.get(id).tag == "ol";
        let start = tree.attr(id, "start").trim();
        let mut number = if !start.is_empty() && start.bytes().all(|b| b.is_ascii_digit()) {
            start.parse::<u64>().unwrap_or(1)
        } else {
            1
        };
        let mut items = Vec::new();
        for child in &tree.get(id).children {
            let (blocks, loose) = match child {
                Child::Text(t) => {
                    if t.trim().is_empty() {
                        continue;
                    }
                    (vec![finish_inline(&escape(&collapse_space(t)))], false)
                }
                Child::Element(e) if tree.get(*e).tag == "li" => {
                    let kids = &tree.get(*e).children;
                    let loose = kids.iter().any(|c| {
                        matches!(c, Child::Element(k)
                            if matches!(tree.get(*k).tag.as_str(), "p" | "pre" | "blockquote"))
                    });
                    (self.blocks(kids), loose)
                }
                Child::Element(e) => (self.blocks(&[Child::Element(*e)]), false),
            };
            let marker = if ordered {
                format!("{number}. ")
            } else {
                "- ".to_owned()
            };
            number += 1;
            let joined = blocks.join(if loose { "\n\n" } else { "\n" });
            let lines: Vec<&str> = joined.split('\n').collect();
            let indent = " ".repeat(marker.chars().count());
            let mut item = vec![format!("{marker}{}", lines[0]).trim_end().to_owned()];
            for line in &lines[1..] {
                item.push(if line.is_empty() {
                    String::new()
                } else {
                    format!("{indent}{line}")
                });
            }
            items.push(item.join("\n"));
        }
        items.join("\n")
    }

    fn inline_children(&self, id: Id) -> String {
        self.0
            .get(id)
            .children
            .iter()
            .map(|c| self.inline(c))
            .collect()
    }

    fn inline(&self, node: &Child) -> String {
        let tree = self.0;
        let id = match node {
            Child::Text(t) => return escape(&collapse_space(t)),
            Child::Element(e) => *e,
        };
        let tag = tree.get(id).tag.as_str();
        match tag {
            "br" => "\n".to_owned(),
            "b" | "strong" => wrap("**", &self.inline_children(id)),
            "i" | "em" => wrap("*", &self.inline_children(id)),
            "code" => code_span(&tree.flat_text(id, " ")),
            "pre" => {
                let mut text = String::new();
                raw_text(tree, id, &mut text);
                code_span(&text)
            }
            "img" => {
                let alt = escape(collapse_space(tree.attr(id, "alt")).trim());
                format!("![{alt}]({})", url(tree.attr(id, "src")))
            }
            "a" => {
                let text = self.inline_children(id);
                let href = tree.attr(id, "href").trim();
                if href.is_empty() {
                    return text;
                }
                let text = if text.trim().is_empty() {
                    escape(href)
                } else {
                    text
                };
                format!("[{}]({})", text.trim(), url(href))
            }
            t if MD_BLOCK.contains(&t) => format!("\n{}\n", self.inline_children(id)),
            _ => self.inline_children(id),
        }
    }
}

/// 把只含格式标签的 HTML 转成 Markdown。
///
/// 支持段落、换行、粗体、斜体、代码、预格式文本、链接、列表、标题、引用、分隔线，以及 `src` 为
/// `data:image/`、`http` 或 `https` 地址的图片。`span`、`div` 和 `font` 只保留内容。其他标签、事件
/// 处理属性、`javascript:` 地址和指向 `data:` 的链接返回 `None`。文本中的 Markdown 字符会被转义。
pub fn html_to_markdown(html: &str) -> Option<String> {
    let tree = parse(html);
    if !markdown_safe(&tree) {
        return None;
    }
    let writer = Writer(&tree);
    Some(writer.blocks(&tree.get(tree.root()).children).join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANDAS_HTML: &str = r#"<div>
<style scoped>
    .dataframe thead tr th {
        text-align: left;
    }
</style>
<table border="1" class="dataframe">
  <thead>
    <tr>
      <th></th>
      <th></th>
      <th colspan="2" halign="left">price</th>
    </tr>
    <tr style="text-align: right;">
      <th></th>
      <th></th>
      <th>min</th>
      <th>max</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <th rowspan="2" valign="top">fruit</th>
      <th>apple</th>
      <td>1.5</td>
      <td>2.0</td>
    </tr>
    <tr>
      <th>pear &amp; fig</th>
      <td>0.5</td>
      <td><b>3.25</b>
      </td>
    </tr>
  </tbody>
</table>
<p>2 rows × 2 columns</p>
</div>"#;

    #[test]
    fn pandas_dataframe_becomes_a_table() {
        let table = html_to_table(PANDAS_HTML).expect("a table");
        assert_eq!(table.caption.as_deref(), Some("2 rows × 2 columns"));
        assert_eq!(table.head.len(), 2);
        let price = &table.head[0][2];
        assert_eq!(
            (price.text.as_str(), price.colspan, price.header),
            ("price", Some(2), Some(true))
        );
        assert!(
            table.head[1]
                .iter()
                .all(|c| c.align.as_deref() == Some("right"))
        );
        let (first, second) = (&table.body[0], &table.body[1]);
        assert_eq!(
            (first[0].text.as_str(), first[0].rowspan, first[0].header),
            ("fruit", Some(2), Some(true))
        );
        assert_eq!(first[2].header, None);
        let texts: Vec<_> = second.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["pear & fig", "0.5", "3.25"]);
    }

    #[test]
    fn formatting_becomes_markdown() {
        let html = "<div><h2>Result</h2><p>Total: <b>3</b> of <i>5</i> * 2 \
            <a href=\"https://example.com/a b\">docs</a><br>next</p>\
            <ul><li>one</li><li>two<ol><li><code>x_1</code></li></ol></li></ul>\
            <pre>\nfor i in x:\n    pass\n</pre></div>";
        assert_eq!(
            html_to_markdown(html).as_deref(),
            Some(
                "## Result\n\n\
                 Total: **3** of *5* \\* 2 [docs](https://example.com/a%20b)\\\nnext\n\n\
                 - one\n- two\n  1. `x_1`\n\n\
                 ```\nfor i in x:\n    pass\n```"
            )
        );
    }

    #[test]
    fn deeply_nested_markup_is_converted() {
        let html = format!("{}x", "<blockquote>".repeat(1000));
        assert!(html_to_markdown(&html).is_some_and(|text| text.ends_with("> x")));
        let html = format!("{}x", "<b>".repeat(50_000));
        assert!(html_to_markdown(&html).is_some_and(|text| text.contains('x')));
    }

    #[test]
    fn active_content_is_not_markdown() {
        assert_eq!(html_to_markdown("<p>a</p><script>alert(1)</script>"), None);
        assert_eq!(html_to_markdown("<p onclick=\"go()\">a</p>"), None);
        assert_eq!(html_to_markdown("<a href=\" javascript:go()\">a</a>"), None);
        assert_eq!(html_to_markdown("<table><tr><td>1</td></tr></table>"), None);
    }
}
