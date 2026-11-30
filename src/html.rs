//! Turns an HTML page into text. This runs in a parsing child, on untrusted input.

use html2text::{Element, Handle, RcDom, config};
use html5ever::{driver::ParseOpts, tendril::TendrilSink};
use reqwest::Url;

use crate::MAX_LINK_BYTES;

/// The width of a page with a table.
const TABLE_WIDTH: usize = 100;
/// A width that nothing reaches, so that rendering at it wraps and splits nothing.
const UNWRAPPED: usize = usize::MAX / 2;

/// The bytes of links and bases that one page may spend on resolving. A page chooses
/// both its base and how many links repeat it, so this bounds the text that resolving
/// adds. Any part of the text can be read, so links past the budget are seen as
/// written.
const RESOLVE_BUDGET: usize = 2_000_000;

/// Converts `html`, resolving its links as a browser showing it at `page_url` would.
/// Links are left as written if that is not a URL.
///
/// `None` is for a rendered page, whose URL after any redirects is not known. Its links
/// are resolved only if its base is absolute, and are otherwise left as written.
pub fn to_text(html: &[u8], page_url: Option<&str>) -> Result<String, html2text::Error> {
    // Without the overflow, deeply nested blocks can fail a whole page with a table.
    let config = config::plain().no_link_wrapping().allow_width_overflow();
    let dom = config.parse_html(html)?;
    let base = match page_url.map(Url::parse) {
        Some(Ok(page)) => fetched_base(find_base_href(&dom.document, html)?, page),
        Some(Err(_)) => None,
        None => find_base_href(&dom.document, html)?.and_then(|href| absolute_base(&href)),
    };
    if let Some(base) = base {
        resolve_links(&dom.document, &base);
    }
    // `html2text` splits whatever does not fit and has no setting against that, so a
    // page is not wrapped at all. One with a table has to be: its columns share the
    // width, and its borders are drawn across all of it, which at `UNWRAPPED` would not
    // fit in memory. Nothing else is drawn or padded to the width.
    let has_table = nodes(&dom.document).any(|node| html_name(&node) == Some("table"));
    let width = if has_table { TABLE_WIDTH } else { UNWRAPPED };
    let tree = config.dom_to_render_tree(&dom)?;
    drop(dom);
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

/// The first `<base href>` that a browser would use.
fn find_base_href(document: &Handle, html: &[u8]) -> Result<Option<String>, html2text::Error> {
    // The text is converted as parsed with scripts off, which reads the inside of
    // `noscript` as markup and can move a `base` out of it. A browser has scripts on,
    // so where that could matter, the base is looked for in a second parse.
    let scripting_matters = nodes(document).any(|node| html_name(&node) == Some("noscript"))
        && html
            .windows(5)
            .any(|bytes| bytes.eq_ignore_ascii_case(b"<base"));
    Ok(if scripting_matters {
        let mut input = html;
        let scripted = html5ever::parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut input)?;
        base_href(&scripted.document)
    } else {
        base_href(document)
    })
}

/// What the relative links of a page read from `page` are resolved against: its
/// `<base href>`, or else its URL. `None` leaves them as written, because the browser's
/// base is too long to repeat in every link.
fn fetched_base(href: Option<String>, page: Url) -> Option<Url> {
    let Some(href) = href else {
        return Some(page);
    };
    if href.len() > MAX_LINK_BYTES {
        return None;
    }
    match page.join(&href) {
        // As the HTML standard has it, these and unusable values leave the page's URL.
        Ok(base) if !is_unusable_base(&base) => short_enough(base),
        _ => Some(page),
    }
}

/// A `<base href>` that means the same whatever the page's URL is, and that relative
/// paths can be built on, unlike a `mailto:` one.
fn absolute_base(href: &str) -> Option<Url> {
    if href.len() > MAX_LINK_BYTES {
        return None;
    }
    let base = Url::parse(href)
        .ok()
        .filter(|base| !is_unusable_base(base) && !base.cannot_be_a_base())?;
    // `https:docs/` is relative on an `https` page, although it parses by itself.
    if matches!(base.scheme(), "http" | "https")
        && !href
            .split_once(':')
            .is_some_and(|(_, rest)| rest.starts_with("//"))
    {
        return None;
    }
    short_enough(base)
}

/// Whether the HTML standard has browsers ignore this base.
fn is_unusable_base(base: &Url) -> bool {
    matches!(base.scheme(), "data" | "javascript")
}

fn short_enough(base: Url) -> Option<Url> {
    (base.as_str().len() <= MAX_LINK_BYTES).then_some(base)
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
