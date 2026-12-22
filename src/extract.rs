use ego_tree::NodeRef;
use scraper::node::Node;
use scraper::{Html, Selector};
use serde::Serialize;
use std::collections::BTreeMap;
use url::Url;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Link {
    pub text: String,
    pub href: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Image {
    pub src: String,
    pub alt: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Extracted {
    pub title: Option<String>,
    pub description: Option<String>,
    pub canonical: Option<String>,
    pub lang: Option<String>,
    pub markdown: String,
    pub text: String,
    pub links: Vec<Link>,
    pub headings: Vec<Heading>,
    pub word_count: usize,
    pub open_graph: BTreeMap<String, String>,
    pub twitter: BTreeMap<String, String>,
    pub json_ld: Vec<serde_json::Value>,
    pub images: Vec<Image>,
    pub author: Option<String>,
    pub published_time: Option<String>,
    pub reading_time_minutes: u32,
}

#[cfg(test)]
pub fn extract(html: &str, base_url: &str) -> Extracted {
    extract_with_options(html, base_url, false)
}

/// Extract page data. When `main_only` is true, Markdown and text prefer
/// `article`, `main` or `[role=main]` instead of the whole body.
pub fn extract_with_options(html: &str, base_url: &str, main_only: bool) -> Extracted {
    let document = Html::parse_document(html);
    let base = Url::parse(base_url).ok();

    let title = select_first_text(&document, "title").or_else(|| {
        ["h1", "h2"]
            .iter()
            .find_map(|selector| select_first_text(&document, selector))
    });
    let description = select_meta_content(&document, "meta[name=\"description\"]");
    let canonical = select_attr(&document, "link[rel=\"canonical\"]", "href");
    let lang = select_attr(&document, "html", "lang");

    let links = extract_links(&document, base.as_ref());
    let images = extract_images(&document, base.as_ref());
    let headings = extract_headings(&document);
    let author = extract_author(&document);
    let published_time = extract_published_time(&document);
    let open_graph = extract_meta_map(&document, "og:");
    let twitter = extract_meta_map(&document, "twitter:");
    let json_ld = extract_json_ld(&document);

    let body = document
        .select(&Selector::parse("body").expect("valid selector"))
        .next();
    let content_root = if main_only {
        ["article", "main", "[role=\"main\"]"]
            .iter()
            .find_map(|selector| {
                Selector::parse(selector)
                    .ok()
                    .and_then(|selector| document.select(&selector).next())
            })
            .or(body)
    } else {
        body
    };
    let mut markdown = String::new();
    if let Some(root) = content_root {
        render_children(root.children(), &mut markdown, base.as_ref(), 0);
    } else {
        render_children(
            document.tree.root().children(),
            &mut markdown,
            base.as_ref(),
            0,
        );
    }
    let markdown = cleanup_markdown(&markdown);

    let text = content_root
        .map(|root| {
            let mut raw = String::new();
            collect_visible_text(*root, &mut raw);
            collapse_whitespace(&raw).trim().to_string()
        })
        .unwrap_or_default();
    let word_count = text.split_whitespace().count();
    let reading_time_minutes = calculate_reading_time_minutes(word_count);

    Extracted {
        title,
        description,
        canonical,
        lang,
        markdown,
        text,
        links,
        headings,
        word_count,
        open_graph,
        twitter,
        json_ld,
        images,
        author,
        published_time,
        reading_time_minutes,
    }
}

fn extract_meta_map(document: &Html, prefix: &str) -> BTreeMap<String, String> {
    let selector = Selector::parse("meta").expect("valid selector");
    let mut map = BTreeMap::new();
    for element in document.select(&selector) {
        let key = element
            .value()
            .attr("property")
            .or_else(|| element.value().attr("name"))
            .map(|value| value.trim().to_ascii_lowercase());
        let content = element.value().attr("content").map(str::trim);
        if let (Some(key), Some(content)) = (key, content) {
            if key.starts_with(prefix) && !content.is_empty() {
                map.entry(key).or_insert_with(|| content.to_string());
            }
        }
    }
    map
}

fn extract_json_ld(document: &Html) -> Vec<serde_json::Value> {
    let selector = Selector::parse("script[type=\"application/ld+json\"]").expect("valid selector");
    let mut values = Vec::new();
    for element in document.select(&selector) {
        let raw = element.text().collect::<String>();
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
            values.push(value);
        }
    }
    values
}

fn select_first_text(document: &Html, selector: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
        .trim()
        .to_string();
    (!text.is_empty()).then_some(text)
}

fn select_meta_content(document: &Html, selector: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let content = element.value().attr("content")?;
    let content = collapse_whitespace(content).trim().to_string();
    (!content.is_empty()).then_some(content)
}

fn select_attr(document: &Html, selector: &str, attr: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let value = element.value().attr(attr)?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn extract_links(document: &Html, base: Option<&Url>) -> Vec<Link> {
    let selector = Selector::parse("a[href]").expect("valid selector");
    let mut links = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for element in document.select(&selector) {
        let raw_href = element.value().attr("href").unwrap_or_default().trim();
        if raw_href.is_empty()
            || raw_href.starts_with('#')
            || raw_href.to_ascii_lowercase().starts_with("javascript:")
        {
            continue;
        }
        let href = resolve_url(base, raw_href);
        let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
            .trim()
            .to_string();
        if seen.insert(href.clone()) {
            links.push(Link { text, href });
        }
    }
    links
}

fn extract_images(document: &Html, base: Option<&Url>) -> Vec<Image> {
    let selector = Selector::parse("img").expect("valid selector");
    let mut images = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for element in document.select(&selector) {
        let raw_src = element
            .value()
            .attr("src")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                element
                    .value()
                    .attr("data-src")
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
        let Some(raw_src) = raw_src else {
            continue;
        };
        let lowercase = raw_src.to_ascii_lowercase();
        if lowercase.starts_with("data:") || lowercase.starts_with("javascript:") {
            continue;
        }
        let src = resolve_url(base, raw_src);
        if !seen.insert(src.clone()) {
            continue;
        }
        let alt = element
            .value()
            .attr("alt")
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        images.push(Image { src, alt });
    }
    images
}

fn extract_author(document: &Html) -> Option<String> {
    meta_content(document, "name", "author")
        .or_else(|| meta_content(document, "property", "article:author"))
}

fn extract_published_time(document: &Html) -> Option<String> {
    meta_content(document, "property", "article:published_time")
        .or_else(|| meta_content(document, "property", "article:modified_time"))
        .or_else(|| meta_content(document, "name", "date"))
        .or_else(|| meta_itemprop_content(document, "datePublished"))
        .or_else(|| {
            let selector = Selector::parse("time[datetime]").ok()?;
            document.select(&selector).find_map(|element| {
                let value = element.value().attr("datetime")?.trim();
                (!value.is_empty()).then(|| value.to_string())
            })
        })
}

fn meta_content(document: &Html, attr: &str, expected: &str) -> Option<String> {
    let selector = Selector::parse("meta").expect("valid selector");
    for element in document.select(&selector) {
        let Some(candidate) = element.value().attr(attr) else {
            continue;
        };
        if !candidate.trim().eq_ignore_ascii_case(expected) {
            continue;
        }
        let Some(content) = element.value().attr("content") else {
            continue;
        };
        let content = content.trim();
        if !content.is_empty() {
            return Some(content.to_string());
        }
    }
    None
}

fn meta_itemprop_content(document: &Html, expected: &str) -> Option<String> {
    let selector = Selector::parse("meta[itemprop]").expect("valid selector");
    for element in document.select(&selector) {
        let Some(itemprop) = element.value().attr("itemprop") else {
            continue;
        };
        if !itemprop
            .split_whitespace()
            .any(|token| token.eq_ignore_ascii_case(expected))
        {
            continue;
        }
        let Some(content) = element.value().attr("content") else {
            continue;
        };
        let content = content.trim();
        if !content.is_empty() {
            return Some(content.to_string());
        }
    }
    None
}

fn calculate_reading_time_minutes(word_count: usize) -> u32 {
    if word_count == 0 {
        0
    } else {
        let minutes = word_count.div_ceil(200);
        u32::try_from(minutes).unwrap_or(u32::MAX)
    }
}

fn extract_headings(document: &Html) -> Vec<Heading> {
    let selector = Selector::parse("h1, h2, h3, h4, h5, h6").expect("valid selector");
    document
        .select(&selector)
        .filter_map(|element| {
            let level = element
                .value()
                .name()
                .strip_prefix('h')?
                .parse::<u8>()
                .ok()?;
            let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
                .trim()
                .to_string();
            (!text.is_empty()).then_some(Heading { level, text })
        })
        .collect()
}

fn resolve_url(base: Option<&Url>, raw: &str) -> String {
    if let Some(base) = base {
        if let Ok(joined) = base.join(raw) {
            return joined.to_string();
        }
    }
    raw.to_string()
}

fn render_children(
    children: ego_tree::iter::Children<'_, Node>,
    out: &mut String,
    base: Option<&Url>,
    list_depth: usize,
) {
    for child in children {
        render_node(child, out, base, list_depth);
    }
}

fn render_node(node: NodeRef<'_, Node>, out: &mut String, base: Option<&Url>, list_depth: usize) {
    match node.value() {
        Node::Text(text) => {
            let collapsed = collapse_whitespace(text);
            if collapsed.trim().is_empty() {
                if !out.is_empty() && !out.ends_with(['\n', ' ']) {
                    out.push(' ');
                }
            } else {
                out.push_str(&collapsed);
            }
        }
        Node::Element(element) => {
            let tag = element.name();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "canvas"
            ) {
                return;
            }
            match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag.trim_start_matches('h').parse::<usize>().unwrap_or(1);
                    ensure_blank_line(out);
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                    render_children(node.children(), out, base, list_depth);
                    out.push('\n');
                }
                "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
                | "figure" | "figcaption" | "thead" | "tbody" | "tr" => {
                    ensure_newline(out);
                    render_children(node.children(), out, base, list_depth);
                    ensure_newline(out);
                }
                "table" => {
                    if !try_render_markdown_table(node, out, base) {
                        ensure_newline(out);
                        let mut raw = String::new();
                        collect_visible_text(node, &mut raw);
                        out.push_str(collapse_whitespace(&raw).trim());
                        out.push('\n');
                        ensure_newline(out);
                    }
                }
                "td" | "th" => {
                    // Reached only when a table could not be rendered as Markdown.
                    render_children(node.children(), out, base, list_depth);
                    out.push(' ');
                }
                "ul" | "ol" => {
                    ensure_newline(out);
                    let ordered = tag == "ol";
                    let indent = "  ".repeat(list_depth);
                    let mut index = if ordered {
                        element
                            .attr("start")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                    } else {
                        0
                    };
                    for child in node.children() {
                        if let Some(element) = child.value().as_element() {
                            if element.name() != "li" {
                                continue;
                            }
                            let mut item = String::new();
                            render_children(child.children(), &mut item, base, list_depth + 1);
                            let item = item.trim_end();
                            ensure_newline(out);
                            out.push_str(&indent);
                            if ordered {
                                out.push_str(&format!("{index}. "));
                                index += 1;
                            } else {
                                out.push_str("- ");
                            }
                            out.push_str(item);
                            ensure_newline(out);
                        }
                    }
                    ensure_newline(out);
                }
                "li" => {
                    let mut item = String::new();
                    render_children(node.children(), &mut item, base, list_depth + 1);
                    let item = item.trim_end();
                    ensure_newline(out);
                    out.push_str(&"  ".repeat(list_depth));
                    out.push_str("- ");
                    out.push_str(item);
                    ensure_newline(out);
                }
                "blockquote" => {
                    let mut inner = String::new();
                    render_children(node.children(), &mut inner, base, list_depth);
                    ensure_blank_line(out);
                    for line in inner.trim().lines() {
                        out.push_str("> ");
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                "pre" => {
                    ensure_blank_line(out);
                    let language = element_language(element).or_else(|| {
                        node.children().find_map(|child| {
                            let child_element = child.value().as_element()?;
                            (child_element.name() == "code")
                                .then(|| element_language(child_element))
                                .flatten()
                        })
                    });
                    let code = collect_text(node);
                    let code = code.trim_matches('\n');
                    let fence = code_fence(code);
                    out.push_str(&fence);
                    if let Some(language) = language {
                        out.push_str(&language);
                    }
                    out.push('\n');
                    out.push_str(code);
                    out.push('\n');
                    out.push_str(&fence);
                    out.push('\n');
                }
                "code" => {
                    out.push('`');
                    render_children(node.children(), out, base, list_depth);
                    out.push('`');
                }
                "strong" | "b" => {
                    out.push_str("**");
                    render_children(node.children(), out, base, list_depth);
                    out.push_str("**");
                }
                "em" | "i" => {
                    out.push('*');
                    render_children(node.children(), out, base, list_depth);
                    out.push('*');
                }
                "del" | "s" => {
                    out.push_str("~~");
                    render_children(node.children(), out, base, list_depth);
                    out.push_str("~~");
                }
                "hr" => {
                    ensure_blank_line(out);
                    out.push_str("---\n");
                }
                "a" => {
                    let href = element
                        .attr("href")
                        .map(|value| resolve_url(base, value.trim()));
                    if let Some(href) =
                        href.filter(|href| !href.is_empty() && !href.starts_with("javascript:"))
                    {
                        out.push('[');
                        render_children(node.children(), out, base, list_depth);
                        out.push_str("](");
                        out.push_str(&href);
                        out.push(')');
                    } else {
                        render_children(node.children(), out, base, list_depth);
                    }
                }
                "img" => {
                    let src = element
                        .attr("src")
                        .map(|value| resolve_url(base, value.trim()));
                    let alt = element.attr("alt").unwrap_or("");
                    if let Some(src) = src.filter(|src| !src.is_empty()) {
                        out.push_str(&format!("![{}]({src})", alt.replace(']', "\\]")));
                    }
                }
                "br" => out.push('\n'),
                _ => render_children(node.children(), out, base, list_depth),
            }
        }
        _ => {}
    }
}

fn element_language(element: &scraper::node::Element) -> Option<String> {
    let class = element.attr("class")?;
    for token in class.split_whitespace() {
        let language = token
            .strip_prefix("language-")
            .or_else(|| token.strip_prefix("lang-"));
        if let Some(language) = language {
            let language = language.trim();
            if !language.is_empty()
                && !language.contains('`')
                && !language.chars().any(char::is_whitespace)
            {
                return Some(language.to_string());
            }
        }
    }
    None
}

fn code_fence(code: &str) -> String {
    let mut longest_run = 0usize;
    let mut current_run = 0usize;
    for ch in code.chars() {
        if ch == '`' {
            current_run += 1;
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    "`".repeat(longest_run.max(2) + 1)
}

fn try_render_markdown_table(
    node: NodeRef<'_, Node>,
    out: &mut String,
    base: Option<&Url>,
) -> bool {
    let mut rows: Vec<Vec<String>> = Vec::new();
    if !collect_table_rows(node, &mut rows, base) || rows.is_empty() {
        return false;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return false;
    }
    ensure_blank_line(out);
    push_table_row(out, &rows[0], columns);
    out.push('|');
    for _ in 0..columns {
        out.push_str(" --- |");
    }
    out.push('\n');
    for row in &rows[1..] {
        push_table_row(out, row, columns);
    }
    true
}

fn collect_table_rows(
    node: NodeRef<'_, Node>,
    rows: &mut Vec<Vec<String>>,
    base: Option<&Url>,
) -> bool {
    for child in node.children() {
        let Some(element) = child.value().as_element() else {
            continue;
        };
        match element.name() {
            "thead" | "tbody" | "tfoot" => {
                if !collect_table_rows(child, rows, base) {
                    return false;
                }
            }
            "tr" => {
                let mut cells = Vec::new();
                for cell in child.children() {
                    let Some(cell_element) = cell.value().as_element() else {
                        continue;
                    };
                    if !matches!(cell_element.name(), "th" | "td") {
                        continue;
                    }
                    if cell_element.attr("colspan").is_some()
                        || cell_element.attr("rowspan").is_some()
                        || contains_table_descendant(cell)
                    {
                        return false;
                    }
                    let mut raw = String::new();
                    render_children(cell.children(), &mut raw, base, 0);
                    cells.push(markdown_table_cell(&raw));
                }
                if cells.is_empty() {
                    return false;
                }
                rows.push(cells);
            }
            _ => {}
        }
    }
    true
}

fn contains_table_descendant(node: NodeRef<'_, Node>) -> bool {
    node.children().any(|child| {
        child
            .value()
            .as_element()
            .is_some_and(|element| element.name() == "table" || contains_table_descendant(child))
    })
}

fn markdown_table_cell(raw: &str) -> String {
    collapse_whitespace(raw).trim().replace('|', "\\|")
}

fn push_table_row(out: &mut String, cells: &[String], columns: usize) {
    out.push('|');
    for column in 0..columns {
        out.push(' ');
        if let Some(cell) = cells.get(column) {
            out.push_str(cell);
        }
        out.push_str(" |");
    }
    out.push('\n');
}

fn collect_text(node: NodeRef<'_, Node>) -> String {
    match node.value() {
        Node::Text(text) => text.to_string(),
        Node::Element(_) => node.children().map(collect_text).collect(),
        _ => String::new(),
    }
}

fn collect_visible_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(text),
        Node::Element(element) => {
            let tag = element.name();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "canvas"
            ) {
                return;
            }
            let block = matches!(
                tag,
                "p" | "div"
                    | "section"
                    | "article"
                    | "main"
                    | "header"
                    | "footer"
                    | "aside"
                    | "li"
                    | "tr"
                    | "td"
                    | "th"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "br"
            );
            if block {
                out.push(' ');
            }
            for child in node.children() {
                collect_visible_text(child, out);
            }
            if block {
                out.push(' ');
            }
        }
        _ => {}
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
    }
}

fn collapse_whitespace(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn cleanup_markdown(markdown: &str) -> String {
    let mut lines: Vec<String> = markdown
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let mut out = String::new();
    let mut blank_run = 0;
    for line in lines {
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTML: &str = r#"
        <!doctype html>
        <html lang="en">
        <head>
            <title>  Example   Page </title>
            <meta name="description" content="A test page">
            <link rel="canonical" href="/canonical">
        </head>
        <body>
            <nav><a href="/nav">Navigation</a></nav>
            <main>
                <h1>Welcome</h1>
                <p>Hello <strong>world</strong> and <a href="/docs?x=1">docs</a>.</p>
                <ul><li>First</li><li>Second</li></ul>
                <pre>fn main() {}</pre>
                <script>alert('x')</script>
                <img src="/img.png" alt="Logo">
            </main>
        </body>
        </html>
    "#;

    #[test]
    fn extracts_metadata_text_and_links() {
        let extracted = extract(HTML, "https://example.test/page");
        assert_eq!(extracted.title.as_deref(), Some("Example Page"));
        assert_eq!(extracted.description.as_deref(), Some("A test page"));
        assert_eq!(extracted.lang.as_deref(), Some("en"));
        assert_eq!(extracted.canonical.as_deref(), Some("/canonical"));
        assert_eq!(extracted.links.len(), 2);
        assert_eq!(extracted.links[1].href, "https://example.test/docs?x=1");
        assert_eq!(extracted.headings[0].level, 1);
        assert_eq!(extracted.headings[0].text, "Welcome");
        assert!(extracted.text.contains("Hello world and docs."));
        assert!(!extracted.text.contains("alert"));
        assert!(extracted.markdown.contains("# Welcome"));
        assert!(extracted
            .markdown
            .contains("[docs](https://example.test/docs?x=1)"));
        assert!(extracted.markdown.contains("**world**"));
        assert!(extracted.markdown.contains("- First"));
        assert!(extracted.markdown.contains("```"));
        assert!(extracted
            .markdown
            .contains("![Logo](https://example.test/img.png)"));
        assert!(!extracted.markdown.contains("alert"));
    }

    #[test]
    fn handles_empty_or_minimal_html() {
        let extracted = extract(
            "<html><body><p>Only text</p></body></html>",
            "https://x.test",
        );
        assert_eq!(extracted.text, "Only text");
        assert_eq!(extracted.word_count, 2);
        assert!(extracted.title.is_none());
        assert!(extracted.links.is_empty());
    }

    #[test]
    fn collapses_whitespace() {
        assert_eq!(collapse_whitespace("a   b\n\tc "), "a b c ");
    }

    #[test]
    fn renders_simple_tables_as_markdown_and_escapes_pipes() {
        let html = r#"
            <html><body>
              <table>
                <thead><tr><th>Name</th><th>Role</th></tr></thead>
                <tbody>
                  <tr><td>Alice</td><td>Engineer</td></tr>
                  <tr><td>Bob</td><td>A | B</td></tr>
                </tbody>
              </table>
              <table>
                <tr><td>One</td><td>Two</td></tr>
                <tr><td>Three</td></tr>
              </table>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert!(extracted.markdown.contains("| Name | Role |"));
        assert!(extracted.markdown.contains("| --- | --- |"));
        assert!(extracted.markdown.contains("| Alice | Engineer |"));
        assert!(extracted.markdown.contains("| Bob | A \\| B |"));
        assert!(extracted.markdown.contains("| One | Two |"));
        assert!(extracted.markdown.contains("| Three |  |"));
    }

    #[test]
    fn complex_tables_fall_back_to_text() {
        let html = r#"
            <html><body>
              <table>
                <tr><th colspan="2">Header</th></tr>
                <tr><td>Alpha</td><td>Beta</td></tr>
              </table>
              <table>
                <tr><td>Outer<table><tr><td>Inner</td></tr></table></td></tr>
              </table>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert!(!extracted.markdown.contains("| --- |"));
        assert!(extracted.markdown.contains("Header"));
        assert!(extracted.markdown.contains("Alpha"));
        assert!(extracted.markdown.contains("Beta"));
        assert!(extracted.markdown.contains("Outer"));
        assert!(extracted.markdown.contains("Inner"));
    }

    #[test]
    fn renders_code_language_del_hr_and_ordered_list_start() {
        let html = r#"
            <html><body>
              <pre><code class="language-rust">fn main() {}</code></pre>
              <pre><code class="lang-python">print("hi")</code></pre>
              <pre>plain | code</pre>
              <p>Old <del>removed</del> and <s>struck</s>.</p>
              <hr>
              <ol start="3"><li>Three</li><li>Four</li></ol>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert!(extracted.markdown.contains("```rust\nfn main() {}\n```"));
        assert!(extracted.markdown.contains("```python\nprint(\"hi\")\n```"));
        assert!(extracted.markdown.contains("```\nplain | code\n```"));
        assert!(extracted
            .markdown
            .contains("Old ~~removed~~ and ~~struck~~."));
        assert!(extracted.markdown.lines().any(|line| line == "---"));
        assert!(extracted.markdown.contains("3. Three"));
        assert!(extracted.markdown.contains("4. Four"));
    }

    #[test]
    fn extracts_open_graph_twitter_json_ld_and_main_content() {
        let html = r#"
            <html><head>
              <meta property="og:title" content="OG Title">
              <meta property="og:image" content="https://example.test/og.png">
              <meta name="twitter:card" content="summary_large_image">
              <script type="application/ld+json">{"@context":"https://schema.org","@type":"Article","headline":"LD"}</script>
            </head><body>
              <nav>Site navigation</nav>
              <article><h1>Article heading</h1><p>Main article text.</p></article>
              <footer>Footer text</footer>
            </body></html>
        "#;
        let extracted = extract_with_options(html, "https://example.test/post", true);
        assert_eq!(
            extracted.open_graph.get("og:title").map(String::as_str),
            Some("OG Title")
        );
        assert_eq!(
            extracted.twitter.get("twitter:card").map(String::as_str),
            Some("summary_large_image")
        );
        assert_eq!(extracted.json_ld.len(), 1);
        assert_eq!(extracted.json_ld[0]["headline"], "LD");
        assert!(extracted.text.contains("Main article text."));
        assert!(!extracted.text.contains("Site navigation"));
        assert!(!extracted.text.contains("Footer text"));
        assert!(extracted.markdown.contains("# Article heading"));
    }

    #[test]
    fn extracts_images_with_resolution_dedupe_and_fallbacks() {
        let html = r#"
            <html><body>
              <img src="/img/logo.png" alt="  Logo  ">
              <img src="https://example.test/img/logo.png" alt="Duplicate">
              <img src="//cdn.example.test/banner.png" alt="Banner">
              <img src="../photo.jpg">
              <img src="" data-src="lazy.png" alt="Lazy">
              <img data-src="/only-data-src.png" alt="Only data-src">
              <img src="data:image/png;base64,AAAA" alt="Inline">
              <img src="javascript:void(0)" alt="Script">
              <img src="   ">
              <img src="rel/path.svg" alt="Svg">
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test/blog/post/");
        assert_eq!(
            extracted.images,
            vec![
                Image {
                    src: "https://example.test/img/logo.png".to_string(),
                    alt: "Logo".to_string(),
                },
                Image {
                    src: "https://cdn.example.test/banner.png".to_string(),
                    alt: "Banner".to_string(),
                },
                Image {
                    src: "https://example.test/blog/photo.jpg".to_string(),
                    alt: String::new(),
                },
                Image {
                    src: "https://example.test/blog/post/lazy.png".to_string(),
                    alt: "Lazy".to_string(),
                },
                Image {
                    src: "https://example.test/only-data-src.png".to_string(),
                    alt: "Only data-src".to_string(),
                },
                Image {
                    src: "https://example.test/blog/post/rel/path.svg".to_string(),
                    alt: "Svg".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extracts_author_from_meta_fallbacks() {
        let by_name = extract(
            r#"<html><head><meta name="author" content="  Alice  "></head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(by_name.author.as_deref(), Some("Alice"));

        let by_property = extract(
            r#"<html><head><meta property="article:author" content=" Bob "></head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(by_property.author.as_deref(), Some("Bob"));

        let preferred = extract(
            r#"<html><head><meta property="article:author" content="Bob"><meta name="author" content="Alice"></head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(preferred.author.as_deref(), Some("Alice"));

        let empty_falls_back = extract(
            r#"<html><head><meta name="author" content="   "><meta property="article:author" content=" Bob "></head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(empty_falls_back.author.as_deref(), Some("Bob"));

        let missing = extract(
            "<html><head></head><body>x</body></html>",
            "https://example.test",
        );
        assert!(missing.author.is_none());
    }

    #[test]
    fn extracts_published_time_in_priority_order() {
        let cases = [
            (
                r#"<meta property="article:published_time" content=" 2026-01-02T03:04:05Z ">"#,
                Some("2026-01-02T03:04:05Z"),
            ),
            (
                r#"<meta property="article:modified_time" content="2026-01-03">"#,
                Some("2026-01-03"),
            ),
            (
                r#"<meta name="date" content="2026-01-04">"#,
                Some("2026-01-04"),
            ),
            (
                r#"<meta itemprop="datePublished" content="2026-01-05">"#,
                Some("2026-01-05"),
            ),
            (
                r#"<time datetime=" 2026-01-06 ">January 6</time>"#,
                Some("2026-01-06"),
            ),
            ("", None),
        ];
        for (head, expected) in cases {
            let html = format!("<html><head>{head}</head><body>x</body></html>");
            let extracted = extract(&html, "https://example.test");
            assert_eq!(
                extracted.published_time.as_deref(),
                expected,
                "head: {head}"
            );
        }

        let priority = extract(
            r#"<html><head>
              <meta property="article:modified_time" content="modified">
              <meta name="date" content="date">
              <meta property="article:published_time" content="published">
            </head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(priority.published_time.as_deref(), Some("published"));

        let empty_falls_back = extract(
            r#"<html><head>
              <meta property="article:published_time" content="  ">
              <meta property="article:modified_time" content="modified">
            </head><body>x</body></html>"#,
            "https://example.test",
        );
        assert_eq!(empty_falls_back.published_time.as_deref(), Some("modified"));

        let empty_time_falls_back = extract(
            r#"<html><head></head><body>
              <time datetime="  ">Empty</time>
              <time datetime="2026-02-03">Fallback</time>
            </body></html>"#,
            "https://example.test",
        );
        assert_eq!(
            empty_time_falls_back.published_time.as_deref(),
            Some("2026-02-03")
        );
    }

    #[test]
    fn computes_reading_time_minutes() {
        assert_eq!(calculate_reading_time_minutes(0), 0);
        assert_eq!(calculate_reading_time_minutes(1), 1);
        assert_eq!(calculate_reading_time_minutes(199), 1);
        assert_eq!(calculate_reading_time_minutes(200), 1);
        assert_eq!(calculate_reading_time_minutes(201), 2);
        assert_eq!(calculate_reading_time_minutes(400), 2);
        assert_eq!(calculate_reading_time_minutes(401), 3);

        let empty = extract("<html><body></body></html>", "https://example.test");
        assert_eq!(empty.word_count, 0);
        assert_eq!(empty.reading_time_minutes, 0);

        let words = (0..201).map(|_| "word").collect::<Vec<_>>().join(" ");
        let html = format!("<html><body><p>{words}</p></body></html>");
        let extracted = extract(&html, "https://example.test");
        assert_eq!(extracted.word_count, 201);
        assert_eq!(extracted.reading_time_minutes, 2);
    }

    #[test]
    fn renders_nested_lists_with_two_space_indentation() {
        let html = r#"
            <html><body>
              <ul>
                <li>Parent
                  <ul>
                    <li>Child one</li>
                    <li>Child two
                      <ul>
                        <li>Grandchild</li>
                      </ul>
                    </li>
                  </ul>
                </li>
                <li>Sibling</li>
              </ul>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert_eq!(
            extracted.markdown,
            "- Parent\n  - Child one\n  - Child two\n    - Grandchild\n- Sibling"
        );
    }

    #[test]
    fn renders_nested_ordered_lists_and_mixed_nesting() {
        let html = r#"
            <html><body>
              <ol start="2">
                <li>Second
                  <ol>
                    <li>Nested second</li>
                    <li>Nested third
                      <ul><li>Bullet</li></ul>
                    </li>
                  </ol>
                </li>
                <li>Third</li>
              </ol>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert_eq!(
            extracted.markdown,
            "2. Second\n  1. Nested second\n  2. Nested third\n    - Bullet\n3. Third"
        );
    }

    #[test]
    fn keeps_flat_list_output_compatible() {
        let html = r#"
            <html><body>
              <ul><li>First</li><li>Second</li></ul>
              <ol><li>One</li><li>Two</li></ol>
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test");
        assert_eq!(extracted.markdown, "- First\n- Second\n1. One\n2. Two");
    }

    #[test]
    fn serializes_new_and_existing_extraction_fields_to_json() {
        let html = r#"
            <html lang="en"><head>
              <title>JSON Page</title>
              <meta name="description" content="Desc">
              <meta name="author" content="Alice">
              <meta property="article:published_time" content="2026-01-02T03:04:05Z">
            </head><body>
              <h1>Heading</h1>
              <p>One two three.</p>
              <img src="/a.png" alt="A">
              <img src="/a.png" alt="duplicate">
              <img src="/b.png" alt="B">
            </body></html>
        "#;
        let extracted = extract(html, "https://example.test/page");
        let value = serde_json::to_value(&extracted).expect("extracted should serialize");
        assert_eq!(value["title"], "JSON Page");
        assert_eq!(value["description"], "Desc");
        assert_eq!(value["lang"], "en");
        assert_eq!(value["word_count"], 4);
        assert_eq!(value["author"], "Alice");
        assert_eq!(value["published_time"], "2026-01-02T03:04:05Z");
        assert_eq!(value["reading_time_minutes"], 1);
        assert_eq!(
            value["images"],
            serde_json::json!([
                {"src": "https://example.test/a.png", "alt": "A"},
                {"src": "https://example.test/b.png", "alt": "B"}
            ])
        );
        for key in [
            "canonical",
            "markdown",
            "text",
            "links",
            "headings",
            "open_graph",
            "twitter",
            "json_ld",
        ] {
            assert!(value.get(key).is_some(), "missing field {key}");
        }
        assert!(value["canonical"].is_null());

        let minimal = extract(
            "<html><body><p>text</p></body></html>",
            "https://example.test",
        );
        let value = serde_json::to_value(&minimal).expect("minimal extracted should serialize");
        assert!(value["author"].is_null());
        assert!(value["published_time"].is_null());
        assert_eq!(value["images"], serde_json::json!([]));
        assert_eq!(value["reading_time_minutes"], 1);
    }
}
