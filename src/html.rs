//! Turns an HTML page into text. This runs in a parsing child, on untrusted input.

use html2text::{
    Element, Handle, RcDom, RenderTree, config,
    render::{PlainDecorator, TextDecorator},
};
use html5ever::{driver::ParseOpts, tendril::TendrilSink};
use reqwest::Url;
use unicode_width::UnicodeWidthChar;

use crate::MAX_LINK_BYTES;

/// The usual width of the text.
const WIDTH: usize = 100;
/// A width that nothing reaches, so that rendering at it wraps and splits nothing.
const UNWRAPPED: usize = usize::MAX / 2;

/// The bytes of links and bases that one page may spend on resolving. A page chooses
/// both its base and how many links repeat it, and a page of text this long is far past
/// what is returned.
const RESOLVE_BUDGET: usize = 2_000_000;

/// Converts `html`, resolving its links as a browser showing it at `page_url` would.
/// Links are left as written if that is not a URL.
pub fn to_text(html: &[u8], page_url: &str) -> Result<String, html2text::Error> {
    // Without the overflow, deeply nested blocks can fail the whole page.
    let config = config::plain().no_link_wrapping().allow_width_overflow();
    let dom = config.parse_html(html)?;
    if let Ok(page) = Url::parse(page_url)
        && let Some(base) = base_url(&dom.document, html, page)?
    {
        resolve_links(&dom.document, &base);
    }
    let has_table = nodes(&dom.document).any(|node| html_name(&node) == Some("table"));
    let tree = config.dom_to_render_tree(&dom)?;
    drop(dom);
    // A wider page would lay its tables out differently and pad their rows further.
    let width = if has_table {
        WIDTH
    } else {
        unsplit_width(tree.clone())?.max(WIDTH)
    };
    config.render_to_string(tree, width)
}

/// `root` and what is under it, in document order. Without recursion: a page chooses
/// the depth.
fn nodes(root: &Handle) -> impl Iterator<Item = Handle> {
    let mut waiting = vec![root.clone()];
    std::iter::from_fn(move || {
        let node = waiting.pop()?;
        waiting.extend(node.children.borrow().iter().rev().cloned());
        Some(node)
    })
}

/// The name of an HTML element, or `None` for any other node, including SVG ones.
fn html_name(node: &Handle) -> Option<&str> {
    match &node.data {
        Element { name, .. } if &*name.ns == "http://www.w3.org/1999/xhtml" => Some(&name.local),
        _ => None,
    }
}

fn attribute(node: &Handle, wanted: &str) -> Option<String> {
    let Element { attrs, .. } = &node.data else {
        return None;
    };
    attrs
        .borrow()
        .iter()
        .find(|attribute| &*attribute.name.local == wanted)
        .map(|attribute| attribute.value.to_string())
}

/// What relative links are resolved against: the first `<base href>`, or else the
/// page's URL. `None` leaves them as written, because the browser's base is too long
/// to repeat in every link.
fn base_url(document: &Handle, html: &[u8], page: Url) -> Result<Option<Url>, html2text::Error> {
    // The text is converted as parsed with scripts off, which reads the inside of
    // `noscript` as markup and can move a `base` out of it. A browser has scripts on,
    // so where that could matter, the base is looked for in a second parse.
    let scripting_matters = nodes(document).any(|node| html_name(&node) == Some("noscript"))
        && html
            .windows(5)
            .any(|bytes| bytes.eq_ignore_ascii_case(b"<base"));
    let href = if scripting_matters {
        let mut input = html;
        let scripted = html5ever::parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut input)?;
        base_href(&scripted.document)
    } else {
        base_href(document)
    };
    let Some(href) = href else {
        return Ok(Some(page));
    };
    if href.len() > MAX_LINK_BYTES {
        return Ok(None);
    }
    Ok(match page.join(&href) {
        // As the HTML standard has it, these and unusable values leave the page's URL.
        Ok(base) if !matches!(base.scheme(), "data" | "javascript") => {
            (base.as_str().len() <= MAX_LINK_BYTES).then_some(base)
        }
        _ => Some(page),
    })
}

fn base_href(document: &Handle) -> Option<String> {
    nodes(document)
        .filter(|node| html_name(node) == Some("base"))
        .find_map(|node| attribute(&node, "href"))
}

/// Resolves links in document order until the budget is spent, which bounds both the
/// work and the text added. Later links stay as written.
fn resolve_links(document: &Handle, base: &Url) {
    let mut budget = RESOLVE_BUDGET;
    for node in nodes(document) {
        if html_name(&node) == Some("a")
            && let Element { attrs, .. } = &node.data
            && let Some(href) = attrs
                .borrow_mut()
                .iter_mut()
                .find(|attribute| &*attribute.name.local == "href")
            && href.value.len() <= MAX_LINK_BYTES
            && !is_absolute(&href.value)
        {
            // Charged whether or not it resolves: trying costs as much.
            let cost = base.as_str().len() + href.value.len();
            match budget.checked_sub(cost) {
                Some(left) => {
                    budget = left;
                    if let Some(absolute) = resolve(base, &href.value) {
                        href.value = absolute.as_str().into();
                    }
                }
                None => budget = 0,
            }
        }
    }
}

/// The absolute form of a relative `href`, if it has one that is not too long.
fn resolve(base: &Url, href: &str) -> Option<String> {
    let absolute = String::from(base.join(href).ok()?);
    (absolute.len() <= MAX_LINK_BYTES).then_some(absolute)
}

/// Whether a browser would read `href` without looking at the base, and it can be
/// printed as it is. Only the scheme is read, so that this costs next to nothing.
fn is_absolute(href: &str) -> bool {
    let Some((scheme, rest)) = href.split_once(':') else {
        return false;
    };
    if !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    {
        return false;
    }
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return true;
    }
    // `http:page` is relative to an `http` base. Spaces and line breaks would spoil
    // the printed link.
    rest.starts_with("//") && !href.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// The width at which no word or preformatted line of a page without tables is
/// split. `html2text` splits whatever is wider than the room it has and has no setting
/// against that, so this measures what it prints when nothing is wrapped.
fn unsplit_width(tree: RenderTree) -> Result<usize, html2text::Error> {
    let lines = config::with_decorator(Measuring(PlainDecorator::new()))
        .link_footnotes(true)
        .allow_width_overflow()
        .render_to_lines(tree, UNWRAPPED)?;
    let widths = lines.iter().map(|line| {
        let preformatted = line.tagged_strings().any(|part| part.tag.contains(&true));
        let text: String = line.tagged_strings().map(|part| part.s.as_str()).collect();
        if preformatted {
            columns(&text)
        } else {
            wrapped_width(&text)
        }
    });
    Ok(widths.max().unwrap_or(0))
}

fn columns(text: &str) -> usize {
    text.chars().filter_map(UnicodeWidthChar::width).sum()
}

/// The room that a line outside preformatted text needs once it is wrapped: its
/// longest word, after the prefixes of the blocks it is in.
fn wrapped_width(line: &str) -> usize {
    let mut text = line.trim_start_matches(' ');
    // List, quote and heading markers.
    while let Some((first, rest)) = text.split_once(' ')
        && is_marker(first)
    {
        text = rest.trim_start_matches(' ');
    }
    let longest = text
        // Chinese and Japanese text has no spaces and may be broken anywhere, so
        // double-width characters do not count.
        .split(|c: char| (c.is_whitespace() && c != '\u{a0}') || c.width() == Some(2))
        .map(columns)
        .max()
        .unwrap_or(0);
    columns(line) - columns(text) + longest
}

fn is_marker(word: &str) -> bool {
    matches!(word, "*" | ">")
        || (!word.is_empty() && word.bytes().all(|byte| byte == b'#'))
        || word.strip_suffix('.').is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Prints the same text as `PlainDecorator`, marking the preformatted parts, and
/// without the list of footnotes: link targets are never wrapped.
struct Measuring(PlainDecorator);

/// Drops the annotation of `PlainDecorator`, which says nothing.
fn unmarked((text, ()): (String, ())) -> (String, bool) {
    (text, false)
}

impl TextDecorator for Measuring {
    /// Whether the text is preformatted.
    type Annotation = bool;

    fn decorate_link_start(&mut self, url: &str) -> (String, bool) {
        unmarked(self.0.decorate_link_start(url))
    }

    fn decorate_link_end(&mut self) -> String {
        self.0.decorate_link_end()
    }

    fn decorate_em_start(&self) -> (String, bool) {
        unmarked(self.0.decorate_em_start())
    }

    fn decorate_em_end(&self) -> String {
        self.0.decorate_em_end()
    }

    fn decorate_strong_start(&self) -> (String, bool) {
        unmarked(self.0.decorate_strong_start())
    }

    fn decorate_strong_end(&self) -> String {
        self.0.decorate_strong_end()
    }

    fn decorate_strikeout_start(&self) -> (String, bool) {
        unmarked(self.0.decorate_strikeout_start())
    }

    fn decorate_strikeout_end(&self) -> String {
        self.0.decorate_strikeout_end()
    }

    fn decorate_code_start(&self) -> (String, bool) {
        unmarked(self.0.decorate_code_start())
    }

    fn decorate_code_end(&self) -> String {
        self.0.decorate_code_end()
    }

    fn decorate_preformat_first(&self) -> bool {
        true
    }

    fn decorate_preformat_cont(&self) -> bool {
        true
    }

    fn decorate_image(&mut self, src: &str, title: &str) -> (String, bool) {
        unmarked(self.0.decorate_image(src, title))
    }

    fn header_prefix(&self, level: usize) -> String {
        self.0.header_prefix(level)
    }

    fn quote_prefix(&self) -> String {
        self.0.quote_prefix()
    }

    fn unordered_item_prefix(&self) -> String {
        self.0.unordered_item_prefix()
    }

    fn ordered_item_prefix(&self, i: i64) -> String {
        self.0.ordered_item_prefix(i)
    }

    fn make_subblock_decorator(&self) -> Self {
        Measuring(self.0.make_subblock_decorator())
    }

    fn finalise(&mut self, _: Vec<String>) -> Vec<html2text::render::TaggedLine<bool>> {
        Vec::new()
    }
}
