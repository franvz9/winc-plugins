//! 把 HTML 解析成元素树，并提取其中可见的文本。

use std::sync::LazyLock;

use regex::Regex;

const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// 出现这些标签的开始标签时，仍未结束的段落随之结束。
const CLOSES_P: [&str; 27] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "div",
    "dl",
    "fieldset",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];
const P_SCOPE: [&str; 7] = ["blockquote", "button", "div", "li", "table", "td", "th"];

type Rule = (&'static [&'static str], &'static [&'static str]);

const SECTION_RULE: Rule = (&["thead", "tbody", "tfoot", "tr", "td", "th"], &["table"]);

/// 一个开始标签所结束的标签，以及查找它们时停止的标签。
fn implied_end(tag: &str) -> Option<Rule> {
    Some(match tag {
        "li" => (&["li"], &["ul", "ol"]),
        "td" | "th" => (&["td", "th"], &["tr", "table"]),
        "tr" => (&["tr", "td", "th"], &["table", "thead", "tbody", "tfoot"]),
        "thead" | "tbody" | "tfoot" => SECTION_RULE,
        _ => return None,
    })
}

/// [`tokenize`] 找到的一段标记文本。
#[derive(Debug, PartialEq)]
pub enum Token {
    Start {
        tag: String,
        attrs: Vec<(String, String)>,
        selfclosing: bool,
    },
    End(String),
    Data(String),
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn decode(text: &str) -> String {
    if text.contains('&') {
        html_escape::decode_html_entities(text).into_owned()
    } else {
        text.to_owned()
    }
}

/// 读取 `at` 处的开始标签，该处是 `<` 加一个字母。返回标记和 `>` 之后的偏移，标签未闭合时返回
/// `None`。
fn start_tag(html: &str, at: usize) -> Option<(Token, usize)> {
    let bytes = html.as_bytes();
    let mut i = at + 1;
    while i < bytes.len() && !(is_space(bytes[i]) || matches!(bytes[i], b'/' | b'>' | 0)) {
        i += 1;
    }
    let tag = html[at + 1..i].to_ascii_lowercase();
    let mut attrs: Vec<(String, String)> = Vec::new();
    loop {
        while i < bytes.len()
            && (is_space(bytes[i]) || (bytes[i] == b'/' && bytes.get(i + 1) != Some(&b'>')))
        {
            i += 1;
        }
        match bytes.get(i)? {
            b'>' => {
                return Some((
                    Token::Start {
                        tag,
                        attrs,
                        selfclosing: false,
                    },
                    i + 1,
                ));
            }
            b'/' => {
                return Some((
                    Token::Start {
                        tag,
                        attrs,
                        selfclosing: true,
                    },
                    i + 2,
                ));
            }
            _ => {}
        }
        let name_start = i;
        i += 1;
        while i < bytes.len() && !(is_space(bytes[i]) || matches!(bytes[i], b'/' | b'=' | b'>')) {
            i += 1;
        }
        let name = html[name_start..i].to_ascii_lowercase();
        let mut j = i;
        while j < bytes.len() && is_space(bytes[j]) {
            j += 1;
        }
        let mut value = String::new();
        if bytes.get(j) == Some(&b'=') {
            while bytes.get(j) == Some(&b'=') {
                j += 1;
            }
            while j < bytes.len() && is_space(bytes[j]) {
                j += 1;
            }
            match bytes.get(j) {
                Some(&q) if q == b'\'' || q == b'"' => {
                    if let Some(close) = html[j + 1..].find(q as char) {
                        value = decode(&html[j + 1..j + 1 + close]);
                        j += close + 2;
                    }
                }
                _ => {
                    let from = j;
                    while j < bytes.len() && !(is_space(bytes[j]) || bytes[j] == b'>') {
                        j += 1;
                    }
                    value = decode(&html[from..j]);
                }
            }
            i = j;
        }
        match attrs.iter_mut().find(|(n, _)| *n == name) {
            Some(entry) => entry.1 = value,
            None => attrs.push((name, value)),
        }
    }
}

fn end_of_raw_text(html: &str, from: usize, tag: &str) -> usize {
    let lower = html[from..].to_ascii_lowercase();
    let needle = format!("</{tag}");
    let mut search = 0;
    while let Some(found) = lower[search..].find(&needle) {
        let at = search + found;
        let after = lower.as_bytes().get(at + needle.len());
        if after.is_none_or(|b| is_space(*b) || matches!(b, b'>' | b'/')) {
            return from + at;
        }
        search = at + needle.len();
    }
    html.len()
}

/// 把标记文本拆成开始标签、结束标签和文本。文本和属性值中的实体会被解码，注释、声明和处理指令被丢
/// 弃，`script` 和 `style` 的内容原样保留。
pub fn tokenize(html: &str, mut emit: impl FnMut(Token)) {
    let bytes = html.as_bytes();
    let mut pos = 0;
    let mut text_from = 0;
    let flush = |emit: &mut dyn FnMut(Token), from: usize, to: usize| {
        if to > from {
            emit(Token::Data(decode(&html[from..to])));
        }
    };
    while pos < bytes.len() {
        let Some(found) = html[pos..].find('<') else {
            break;
        };
        let at = pos + found;
        let next = bytes.get(at + 1).copied();
        let mut handled = None;
        match next {
            Some(b'!') if html[at..].starts_with("<!--") => {
                handled = Some(
                    html[at + 4..]
                        .find("-->")
                        .map_or(html.len(), |e| at + 4 + e + 3),
                );
            }
            Some(b'!' | b'?') => {
                handled = html[at..].find('>').map(|e| at + e + 1);
            }
            Some(b'/') => {
                let rest = &html[at + 2..];
                if rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                    if let Some(close) = rest.find('>') {
                        let name: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || "-.:_".contains(*c))
                            .collect();
                        flush(&mut emit, text_from, at);
                        emit(Token::End(name.to_ascii_lowercase()));
                        handled = Some(at + 2 + close + 1);
                    }
                } else {
                    handled = rest.find('>').map(|e| at + 2 + e + 1);
                }
            }
            Some(b) if b.is_ascii_alphabetic() => {
                if let Some((token, end)) = start_tag(html, at) {
                    flush(&mut emit, text_from, at);
                    let raw_tag = match &token {
                        Token::Start {
                            tag,
                            selfclosing: false,
                            ..
                        } if tag == "script" || tag == "style" => Some(tag.clone()),
                        _ => None,
                    };
                    emit(token);
                    if let Some(tag) = raw_tag {
                        let close = end_of_raw_text(html, end, &tag);
                        if close > end {
                            emit(Token::Data(html[end..close].to_owned()));
                        }
                        pos = close;
                        text_from = close;
                        continue;
                    }
                    handled = Some(end);
                }
            }
            _ => {}
        }
        match handled {
            Some(end) => {
                if next == Some(b'!') || next == Some(b'?') || next == Some(b'/') {
                    let is_end_tag = next == Some(b'/')
                        && html
                            .as_bytes()
                            .get(at + 2)
                            .is_some_and(u8::is_ascii_alphabetic);
                    if !is_end_tag {
                        flush(&mut emit, text_from, at);
                    }
                }
                pos = end;
                text_from = end;
            }
            None => pos = at + 1,
        }
    }
    flush(&mut emit, text_from, html.len());
}

pub type Id = usize;

/// 元素的一个子节点。
#[derive(Debug)]
pub enum Child {
    Text(String),
    Element(Id),
}

#[derive(Debug)]
pub struct Element {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Child>,
}

/// 解析后的文档。元素 0 是承载顶层内容的根。
#[derive(Debug)]
pub struct Tree {
    elements: Vec<Element>,
}

impl Tree {
    pub fn root(&self) -> Id {
        0
    }

    pub fn get(&self, id: Id) -> &Element {
        &self.elements[id]
    }

    /// 属性的值，没有时为空字符串。
    pub fn attr(&self, id: Id, name: &str) -> &str {
        self.elements[id]
            .attrs
            .iter()
            .find(|(n, _)| n == name)
            .map_or("", |(_, v)| v.as_str())
    }

    /// `id` 之下的所有元素，按文档顺序。
    pub fn descendants(&self, id: Id) -> Vec<Id> {
        let mut out = Vec::new();
        let mut stack: Vec<Id> = self.elements[id]
            .children
            .iter()
            .rev()
            .filter_map(|c| match c {
                Child::Element(e) => Some(*e),
                Child::Text(_) => None,
            })
            .collect();
        while let Some(next) = stack.pop() {
            out.push(next);
            for child in self.elements[next].children.iter().rev() {
                if let Child::Element(e) = child {
                    stack.push(*e);
                }
            }
        }
        out
    }

    /// 元素是否有以 `on` 开头的属性。
    pub fn has_handler(&self, id: Id) -> bool {
        self.elements[id]
            .attrs
            .iter()
            .any(|(n, _)| n.starts_with("on"))
    }

    /// 元素的全部文本。连续的空白变成一个空格，`<br>` 换成参数 `br`。
    pub fn flat_text(&self, id: Id, br: &str) -> String {
        const BREAK: char = '\0';
        let mut parts = String::new();
        self.collect_text(id, &mut parts);
        let text = collapse_space(&parts);
        let text = break_space().replace_all(&text, "\0");
        text.trim_matches([' ', '\u{a0}']).replace(BREAK, br)
    }

    fn collect_text(&self, id: Id, out: &mut String) {
        for child in &self.elements[id].children {
            match child {
                Child::Text(t) => out.push_str(t),
                Child::Element(e) => match self.elements[*e].tag.as_str() {
                    "br" => out.push('\0'),
                    "script" | "style" => {}
                    _ => self.collect_text(*e, out),
                },
            }
        }
    }
}

fn break_space() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(" ?\0 ?").expect("pattern is valid"));
    &RE
}

/// 把每一段空格、制表符、换行和换页符替换为一个空格。
pub fn collapse_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c') {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// 元素的最大嵌套层数。更深的元素仍是其父元素的子节点，但不再容纳后续内容，使遍历树的递归有界。
const MAX_DEPTH: usize = 256;

/// 解析 HTML。缺失的结束标签按通常的规则补上，嵌套超过 `MAX_DEPTH` 层的元素按空元素处理。
pub fn parse(html: &str) -> Tree {
    let mut tree = Tree {
        elements: vec![Element {
            tag: "#root".to_owned(),
            attrs: Vec::new(),
            children: Vec::new(),
        }],
    };
    let mut stack: Vec<Id> = vec![0];
    tokenize(html, |token| match token {
        Token::Start {
            tag,
            attrs,
            selfclosing,
        } => open(&mut tree, &mut stack, tag, attrs, selfclosing),
        Token::End(tag) => {
            if let Some(i) = (1..stack.len())
                .rev()
                .find(|i| tree.elements[stack[*i]].tag == tag)
            {
                stack.truncate(i);
            }
        }
        Token::Data(data) => {
            let parent = *stack.last().expect("the stack holds the root");
            let children = &mut tree.elements[parent].children;
            match children.last_mut() {
                Some(Child::Text(last)) => last.push_str(&data),
                _ => children.push(Child::Text(data)),
            }
        }
    });
    tree
}

fn open(
    tree: &mut Tree,
    stack: &mut Vec<Id>,
    tag: String,
    attrs: Vec<(String, String)>,
    void: bool,
) {
    let p_rule: Rule = (&["p"], &P_SCOPE);
    let mut rules: Vec<Rule> = Vec::new();
    if let Some(rule) = implied_end(&tag) {
        rules.push(rule);
    }
    if CLOSES_P.contains(&tag.as_str()) {
        rules.push(p_rule);
    }
    for (closable, boundary) in rules {
        let mut target = None;
        for i in (1..stack.len()).rev() {
            let name = tree.elements[stack[i]].tag.as_str();
            if boundary.contains(&name) {
                break;
            }
            if closable.contains(&name) {
                target = Some(i);
            }
        }
        if let Some(target) = target {
            stack.truncate(target);
        }
    }
    let void = void || VOID.contains(&tag.as_str());
    let id = tree.elements.len();
    tree.elements.push(Element {
        tag,
        attrs,
        children: Vec::new(),
    });
    let parent = *stack.last().expect("the stack holds the root");
    tree.elements[parent].children.push(Child::Element(id));
    if !void && stack.len() <= MAX_DEPTH {
        stack.push(id);
    }
}

const INVISIBLE: [&str; 6] = ["script", "style", "link", "meta", "noscript", "template"];

/// HTML 是否显示了脚本、样式表和空白之外的内容。`html`、`head` 和 `body` 只是包装内容。其他元素即使
/// 为空也算，因为脚本可能在其中绘制。
pub fn has_visible_content(html: &str) -> bool {
    let tree = parse(html);
    visible(&tree, tree.root())
}

fn visible(tree: &Tree, id: Id) -> bool {
    for child in &tree.get(id).children {
        match child {
            Child::Text(t) => {
                if !t.trim().is_empty() {
                    return true;
                }
            }
            Child::Element(e) => {
                let tag = tree.get(*e).tag.as_str();
                if matches!(tag, "html" | "head" | "body") {
                    if visible(tree, *e) {
                        return true;
                    }
                } else if tag != "title" && !INVISIBLE.contains(&tag) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_end_tags_are_supplied() {
        let tree = parse("<ul><li>a<li>b</ul><p>x<p>y");
        let root = tree.get(tree.root());
        assert_eq!(root.children.len(), 3);
        let Child::Element(ul) = root.children[0] else {
            panic!("expected a list")
        };
        assert_eq!(tree.get(ul).children.len(), 2);
    }

    #[test]
    fn entities_comments_and_raw_text_are_handled() {
        let tree =
            parse("<p title='a&amp;b'>1 &lt; 2<!-- hidden --></p><script>if (a<b) {}</script>");
        let Child::Element(p) = tree.get(0).children[0] else {
            panic!("expected a paragraph")
        };
        assert_eq!(tree.attr(p, "title"), "a&b");
        assert_eq!(tree.flat_text(p, "\n"), "1 < 2");
        assert!(!has_visible_content("<script>x()</script>\n"));
        assert!(has_visible_content("<div></div>"));
    }
}
