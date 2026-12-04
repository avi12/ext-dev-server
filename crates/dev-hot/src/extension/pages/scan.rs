//! Reads which files an extension page pulls in, the way the browser follows them: the scripts and
//! stylesheets its HTML names, and the modules those scripts import. Built output is regular enough
//! that a scan of tags and string literals finds them; a stray match only adds a file to watch.

const SCRIPT_TAG: &str = "script";
const LINK_TAG: &str = "link";
const STYLESHEET_REL: &str = "stylesheet";
const MODULE_PRELOAD_REL: &str = "modulepreload";
const IMPORT_KEYWORDS: [&str; 2] = ["from", "import"];
/// Opens `new Worker(...)` and `new SharedWorker(...)`.
const WORKER_CONSTRUCTOR: &str = "Worker(";
/// What bundlers wrap a worker's address in.
const WORKER_ADDRESS_WRAPPER: &str = "new URL(";
/// A classic worker's synchronous loads.
const IMPORT_SCRIPTS_CALL: &str = "importScripts(";
const QUOTES: [char; 3] = ['"', '\'', '`'];
const PARENT_SEGMENT: &str = "..";
const SOURCE_MAP_COMMENT: &str = "//# sourceMappingURL=";
const CURRENT_SEGMENT: &str = ".";

/// What a page's HTML names, as paths in the build output.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PageLinks {
    /// `<script src>`, in document order.
    pub(super) scripts: Vec<String>,
    /// `<link rel="stylesheet">`, in document order.
    pub(super) stylesheets: Vec<String>,
    /// `<link rel="modulepreload">`.
    pub(super) preloads: Vec<String>,
}

/// Every `<name ...>` opening tag of `html`, as written between `<` and `>`.
fn tags<'html>(html: &'html str, name: &'html str) -> impl Iterator<Item = &'html str> + 'html {
    let opening = format!("<{name}");
    let mut rest = html;
    std::iter::from_fn(move || loop {
        let start = rest.find(&opening)?;
        let after = rest.get(start + opening.len()..)?;
        let is_whole_name = after.starts_with(|next: char| next.is_whitespace() || next == '>');
        let end = after.find('>')?;
        let tag = after.get(..end)?;
        rest = after.get(end..)?;
        if is_whole_name {
            return Some(tag);
        }
    })
}

/// The value of attribute `name` in one tag, quoted or bare.
fn attribute<'tag>(tag: &'tag str, name: &str) -> Option<&'tag str> {
    let mut rest = tag;
    loop {
        let start = rest.find(name)?;
        let before = rest.get(..start)?;
        let after = rest.get(start + name.len()..)?;
        rest = after;
        let is_attribute_start = before.is_empty() || before.ends_with(char::is_whitespace);
        let Some(value) = after.trim_start().strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        if !is_attribute_start {
            continue;
        }
        let quote = value.chars().next().filter(|first| QUOTES.contains(first));
        let Some(quote) = quote else {
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            return value.get(..end);
        };
        let quoted = value.get(quote.len_utf8()..)?;
        return quoted.get(..quoted.find(quote)?);
    }
}

/// The directory part of an output path, with its trailing slash.
fn directory_of(file: &str) -> &str {
    file.rfind('/')
        .and_then(|end| file.get(..=end))
        .unwrap_or_default()
}

/// `reference`, written in `base`, as a path in the build output; nothing for another origin.
fn resolve(base: &str, reference: &str) -> Option<String> {
    let path = reference.split(['?', '#']).next().unwrap_or_default();
    let is_elsewhere = path.is_empty() || path.contains(':') || path.starts_with("//");
    if is_elsewhere {
        return None;
    }
    let joined = match path.strip_prefix('/') {
        Some(absolute) => absolute.to_owned(),
        None => format!("{}{path}", directory_of(base)),
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "" | CURRENT_SEGMENT => {}
            PARENT_SEGMENT => {
                segments.pop();
            }
            name => segments.push(name),
        }
    }
    Some(segments.join("/"))
}

/// The scripts and stylesheets the page at `file` names.
pub(super) fn page_links(file: &str, html: &str) -> PageLinks {
    let mut links = PageLinks::default();
    let scripts = tags(html, SCRIPT_TAG).filter_map(|tag| attribute(tag, "src"));
    links.scripts = scripts.filter_map(|src| resolve(file, src)).collect();
    for tag in tags(html, LINK_TAG) {
        let Some(href) = attribute(tag, "href").and_then(|href| resolve(file, href)) else {
            continue;
        };
        match attribute(tag, "rel") {
            Some(STYLESHEET_REL) => links.stylesheets.push(href),
            Some(MODULE_PRELOAD_REL) => links.preloads.push(href),
            _ => {}
        }
    }
    links
}

/// Whether an opening tag names a built file, whose name carries a hash of what it holds.
fn is_file_reference(tag: &str) -> bool {
    let is_script = tag.starts_with("<script") && attribute(tag, "src").is_some();
    let rel = attribute(tag, "rel");
    let is_linked_file = tag.starts_with("<link")
        && (rel == Some(STYLESHEET_REL) || rel == Some(MODULE_PRELOAD_REL));
    is_script || is_linked_file
}

/// The page without the tags naming its scripts and stylesheets: a stylesheet change renames the
/// entry script too (its hash covers the stylesheet), and the scripts' own text is compared apart.
pub(super) fn without_file_references(html: &str) -> String {
    let mut kept = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        kept.push_str(before);
        let end = tag.find('>').map_or(tag.len(), |end| end + 1);
        let (opening, after) = tag.split_at(end);
        if !is_file_reference(opening) {
            kept.push_str(opening);
        }
        rest = after;
    }
    kept.push_str(rest);
    kept
}

/// A built script without its source map comment, which names the script's hashed file.
pub(super) fn without_source_map(source: &str) -> &str {
    source
        .rfind(SOURCE_MAP_COMMENT)
        .and_then(|start| source.get(..start))
        .unwrap_or(source)
}

/// The string literal opening `text`, without its quotes.
fn literal(text: &str) -> Option<&str> {
    let quote = text.chars().next().filter(|first| QUOTES.contains(first))?;
    let inner = text.get(quote.len_utf8()..)?;
    inner.get(..inner.find(quote)?)
}

/// The files of the build the script at `file` loads with `importScripts`, in call order; names
/// resolve against `file`, as a classic worker's do against its own script.
pub(crate) fn imported_scripts<'source>(
    file: &'source str,
    source: &'source str,
) -> impl Iterator<Item = String> + 'source {
    source
        .match_indices(IMPORT_SCRIPTS_CALL)
        .filter_map(|(start, call)| source.get(start + call.len()..))
        .flat_map(literal_arguments)
        .filter_map(move |specifier| resolve(file, specifier))
}

/// The string literals leading a call's arguments, `text` starting right after its parenthesis.
fn literal_arguments(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let argument = rest.trim_start();
        let found = literal(argument)?;
        let after = argument.get(found.len() + 2..)?.trim_start();
        rest = after.strip_prefix(',').unwrap_or_default();
        Some(found)
    })
}

/// The files of the build that the script at `file` imports or starts as web workers.
pub(super) fn imported_files<'source>(
    file: &'source str,
    source: &'source str,
) -> impl Iterator<Item = String> + 'source {
    module_imports(source)
        .into_iter()
        .chain(worker_scripts(source))
        .filter_map(move |specifier| resolve(file, specifier))
        .chain(imported_scripts(file, source))
}

/// The relative and root-relative modules a built script imports, statically or dynamically.
fn module_imports(source: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for keyword in IMPORT_KEYWORDS {
        for (start, _) in source.match_indices(keyword) {
            let Some(after) = source.get(start + keyword.len()..) else {
                continue;
            };
            let after = after.trim_start();
            let after = after.strip_prefix('(').map_or(after, str::trim_start);
            let is_local = |specifier: &&str| {
                specifier.starts_with("./")
                    || specifier.starts_with("../")
                    || specifier.starts_with('/')
            };
            if let Some(specifier) = literal(after).filter(is_local) {
                found.push(specifier);
            }
        }
    }
    found
}

/// The scripts a built script starts as web workers. A new worker reads its file anew, so a rebuild
/// of it takes the page that starts it, not the extension. A bare name is taken as beside the
/// script, as the page's own scripts usually are.
fn worker_scripts(source: &str) -> impl Iterator<Item = &str> {
    source
        .match_indices(WORKER_CONSTRUCTOR)
        .filter_map(|(start, constructor)| {
            let after = source.get(start + constructor.len()..)?.trim_start();
            let address = after
                .strip_prefix(WORKER_ADDRESS_WRAPPER)
                .map_or(after, str::trim_start);
            literal(address)
        })
}

#[cfg(test)]
mod tests {
    use crate::extension::pages::scan::*;

    const POPUP: &str = r#"<!DOCTYPE html><html><head>
    <script type="module" crossorigin src="/chunks/popup-A.js"></script>
    <link rel="modulepreload" crossorigin href="/chunks/shared-B.js">
    <link rel="stylesheet" crossorigin href="/assets/popup-C.css">
    <link rel=icon href=icon.png>
  </head><body><div id="app"></div></body></html>"#;

    #[test]
    fn a_page_names_its_scripts_and_stylesheets() {
        let links = page_links("popup.html", POPUP);
        assert_eq!(links.scripts, ["chunks/popup-A.js"]);
        assert_eq!(links.preloads, ["chunks/shared-B.js"]);
        assert_eq!(links.stylesheets, ["assets/popup-C.css"]);
    }

    #[test]
    fn only_the_tags_naming_built_files_are_dropped() {
        let stripped = without_file_references(POPUP);
        assert!(!stripped.contains("popup-C.css") && !stripped.contains("popup-A.js"));
        assert!(!stripped.contains("shared-B.js"));
        assert!(stripped.contains("icon.png") && stripped.contains("</script>"));
        assert_eq!(
            without_source_map(
                "run()
//# sourceMappingURL=data:x"
            ),
            "run()
"
        );
    }

    #[test]
    fn references_resolve_against_the_page() {
        assert_eq!(
            resolve("pages/a.html", "../x/./b.js?v=1").as_deref(),
            Some("x/b.js")
        );
        assert_eq!(
            resolve("pages/a.html", "c.css").as_deref(),
            Some("pages/c.css")
        );
        assert_eq!(resolve("a.html", "https://cdn/x.js"), None);
        assert_eq!(resolve("a.html", "//cdn/x.js"), None);
    }

    #[test]
    fn built_scripts_start_their_workers() {
        let source = r#"new Worker("worker.js");new SharedWorker(new URL("/assets/s.js",import.meta.url));new Worker(url)"#;
        let started: Vec<String> = imported_files("page.js", source).collect();
        assert_eq!(started, ["worker.js", "assets/s.js"]);
    }

    #[test]
    fn a_classic_worker_names_what_it_imports() {
        let source = r#"importScripts("lib.js", '/b/c.js');importScripts(name)"#;
        let found: Vec<String> = imported_scripts("a/worker.js", source).collect();
        assert_eq!(found, ["a/lib.js", "b/c.js"]);
    }

    #[test]
    fn built_scripts_import_their_chunks() {
        let source = r#"import{a as b}from"./shared-B.js";import "/chunks/c.js";const d=()=>import ( './lazy.js' );import x from "svelte";"#;
        assert_eq!(
            module_imports(source),
            ["./shared-B.js", "/chunks/c.js", "./lazy.js"]
        );
    }
}
