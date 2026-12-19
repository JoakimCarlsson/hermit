//! Accessibility snapshots: parse `Accessibility.getFullAXTree` output into a
//! tree and render it as indented `- role "name" [ref=eN]` lines.

use serde_json::Value;

use crate::refs::{NodeKey, RefTable, format_ref};

/// Maximum characters of an accessible name shown in a line.
const MAX_NAME_CHARS: usize = 200;

/// Longest link target shown after ` -> `, in characters.
const MAX_TARGET_CHARS: usize = 80;

/// Role of elements that react to clicks but have no role of their own.
pub const CLICKABLE_ROLE: &str = "clickable";

/// Roles kept in interactive mode besides headings.
const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "option",
    "slider",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "searchbox",
    "spinbutton",
    "treeitem",
    "heading",
    "textarea",
    "colorwell",
    "datetime",
    "date",
    "time",
    "inputtime",
    "pdfactionabletext",
    "alert",
    "alertdialog",
    "status",
    "clickable",
];

/// Roles that never produce a line; their children are re-parented.
const TRANSPARENT_ROLES: &[&str] = &[
    "none",
    "presentation",
    "InlineTextBox",
    "LineBreak",
    "ListMarker",
    "LayoutTable",
    "LayoutTableRow",
    "LayoutTableCell",
    "LabelText",
];

/// Parent marker under which static text is dropped (it repeats a label's text).
const LABEL_PARENT: &str = "\u{0}label";

/// Live-region roles: their text is part of the layout signature, and in
/// interactive mode their text is shown as the name.
const LIVE_ROLES: &[&str] = &["alert", "alertdialog", "status"];

/// AX properties always shown when present, whatever their value.
const ALWAYS_PROPS: &[&str] = &["checked", "expanded", "pressed", "level"];

/// AX properties shown when they are set (value other than `false`).
const FLAG_PROPS: &[&str] = &["disabled", "selected", "required", "readonly", "invalid"];

/// One accessibility node.
#[derive(Clone, Debug)]
pub struct AxNode {
    /// Raw Chrome role.
    pub role: String,
    /// Accessible name.
    pub name: String,
    /// Control value, when the node has one.
    pub value: Option<String>,
    /// Interesting properties as `(name, value)` pairs.
    pub props: Vec<(String, String)>,
    /// Link target as reported by the browser.
    pub href: Option<String>,
    /// Whether the browser marked the node as ignored.
    pub ignored: bool,
    /// Backend DOM node id, `-1` when absent.
    pub backend: i64,
    /// Frame the node lives in.
    pub frame: String,
    /// Loader id of the document the node lives in.
    pub loader: String,
    /// Child node indexes in tree order.
    pub children: Vec<usize>,
    /// Position among non-ignored nodes with the same role and name.
    pub ordinal: usize,
}

/// Raw accessibility nodes of one frame, as returned by CDP.
#[derive(Clone, Debug)]
pub struct FrameAx {
    /// Frame id.
    pub frame_id: String,
    /// Loader id of the frame's document.
    pub loader_id: String,
    /// Parent frame, `None` for the main frame.
    pub parent_frame: Option<String>,
    /// Backend node id of the `<iframe>` element hosting this frame.
    pub owner_backend: Option<i64>,
    /// The `nodes` array of `Accessibility.getFullAXTree`.
    pub nodes: Value,
}

/// Merged accessibility tree of a page including child frames.
#[derive(Clone, Debug, Default)]
pub struct AxTree {
    /// Arena of nodes.
    pub nodes: Vec<AxNode>,
    /// Indexes of root nodes.
    pub roots: Vec<usize>,
    /// Node indexes in depth-first order.
    pub order: Vec<usize>,
    /// URL of the main frame, used to decide link origins.
    pub page_url: String,
    /// Loader id of the main frame's document.
    pub main_loader: String,
}

/// Options of a snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotOptions {
    /// Keep only controls and headings, flatten layout nodes, show link targets.
    pub interactive: bool,
    /// Deepest rendered depth to include (0 is the top level), unlimited when `None`.
    pub max_depth: Option<usize>,
}

/// One rendered snapshot line with the data diffs need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Nesting depth, two spaces of indent per level.
    pub depth: usize,
    /// Ref number of the node.
    pub ref_id: u32,
    /// Role as rendered.
    pub role: String,
    /// Frame the node lives in.
    pub frame: String,
    /// Full line text including indent.
    pub text: String,
}

/// A rendered snapshot.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    /// Lines in document order.
    pub lines: Vec<Line>,
    /// URL of the page when rendered.
    pub url: String,
    /// Options it was rendered with.
    pub opts: SnapshotOptions,
}

impl Rendered {
    /// Joins the lines with newlines (no trailing newline).
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The layout signature: ref, role, frame and depth of every line.
    ///
    /// Names, values and other text are deliberately excluded, with two
    /// exceptions. Lines of role `text` contribute ref `0`: page scripts that
    /// rewrite `textContent` replace the text node, which would otherwise look
    /// like a layout change. Live regions (`alert`, `alertdialog`,
    /// `status`) contribute their whole line, and so do the lines below them
    /// (the full view shows an announcement as child text lines), because
    /// their text is an announcement.
    pub fn signature(&self) -> Vec<(u32, &str, &str, usize, &str)> {
        let mut live_root: Option<usize> = None;
        self.lines
            .iter()
            .map(|l| {
                if live_root.is_some_and(|depth| l.depth <= depth) {
                    live_root = None;
                }
                if live_root.is_none() && LIVE_ROLES.contains(&l.role.as_str()) {
                    live_root = Some(l.depth);
                }
                let r = if l.role == "text" { 0 } else { l.ref_id };
                let live = if live_root.is_some() {
                    l.text.as_str()
                } else {
                    ""
                };
                (r, l.role.as_str(), l.frame.as_str(), l.depth, live)
            })
            .collect()
    }
}

/// Turns a CDP scalar (string, number, bool) into text.
fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Reads `field.value` of an AX value wrapper such as `{"type":..,"value":..}`.
fn ax_value(node: &Value, field: &str) -> Option<String> {
    node.get(field)
        .and_then(|f| f.get("value"))
        .and_then(scalar)
}

/// Maps a raw Chrome role to the name shown in snapshots.
pub fn display_role(raw: &str) -> String {
    match raw {
        "StaticText" => "text".into(),
        "RootWebArea" => "document".into(),
        other => other.to_lowercase(),
    }
}

/// Parses the `nodes` array of one frame into arena nodes.
///
/// Returns the nodes (children indexes local to the returned vector) and the
/// index of the root, when any.
fn parse_frame(frame: &FrameAx) -> (Vec<AxNode>, Option<usize>) {
    let raw = frame.nodes.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut ids = std::collections::HashMap::new();
    for (i, n) in raw.iter().enumerate() {
        if let Some(id) = n.get("nodeId").and_then(Value::as_str) {
            ids.insert(id.to_string(), i);
        }
    }
    let mut nodes = Vec::with_capacity(raw.len());
    let mut root = None;
    for (i, n) in raw.iter().enumerate() {
        let mut props = Vec::new();
        let is_heading = ax_value(n, "role").as_deref() == Some("heading");
        let mut href = None;
        for p in n
            .get("properties")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let (Some(name), Some(val)) =
                (p.get("name").and_then(Value::as_str), ax_value(p, "value"))
            else {
                continue;
            };
            if name == "url" {
                href = Some(val);
            } else if (ALWAYS_PROPS.contains(&name) && (name != "level" || is_heading))
                || FLAG_PROPS.contains(&name)
            {
                props.push((name.to_string(), val));
            }
        }
        let children = n
            .get("childIds")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|id| ids.get(id).copied())
                    .collect()
            })
            .unwrap_or_default();
        if root.is_none() && n.get("parentId").is_none() {
            root = Some(i);
        }
        nodes.push(AxNode {
            role: ax_value(n, "role").unwrap_or_default(),
            name: ax_value(n, "name").unwrap_or_default(),
            value: ax_value(n, "value").filter(|v| !v.is_empty()),
            props,
            href,
            ignored: n.get("ignored").and_then(Value::as_bool).unwrap_or(false),
            backend: n
                .get("backendDOMNodeId")
                .and_then(Value::as_i64)
                .unwrap_or(-1),
            frame: frame.frame_id.clone(),
            loader: frame.loader_id.clone(),
            children,
            ordinal: 0,
        });
    }
    (nodes, root.or(if raw.is_empty() { None } else { Some(0) }))
}

impl AxTree {
    /// Builds a merged tree from per-frame node lists.
    ///
    /// The first frame is the main frame; every other frame is attached under
    /// the node of its owning `<iframe>` (or under its parent frame's root when
    /// the owner is not in the tree).
    pub fn build(frames: &[FrameAx], page_url: &str) -> AxTree {
        let mut tree = AxTree {
            page_url: page_url.to_string(),
            main_loader: frames
                .first()
                .map(|f| f.loader_id.clone())
                .unwrap_or_default(),
            ..AxTree::default()
        };
        let mut frame_roots: Vec<(String, Option<usize>)> = Vec::new();
        for frame in frames {
            let (mut nodes, root) = parse_frame(frame);
            let base = tree.nodes.len();
            for n in &mut nodes {
                for c in &mut n.children {
                    *c += base;
                }
            }
            tree.nodes.extend(nodes);
            frame_roots.push((frame.frame_id.clone(), root.map(|r| r + base)));
        }
        for (i, frame) in frames.iter().enumerate() {
            let Some(parent) = &frame.parent_frame else {
                continue;
            };
            let Some(root) = frame_roots[i].1 else {
                continue;
            };
            let owner = frame.owner_backend.and_then(|b| {
                tree.nodes
                    .iter()
                    .position(|n| n.frame == *parent && n.backend == b)
            });
            let host = owner.or_else(|| {
                frame_roots
                    .iter()
                    .find(|(f, _)| f == parent)
                    .and_then(|(_, r)| *r)
            });
            if let Some(h) = host {
                tree.nodes[h].children.push(root);
            }
        }
        if let Some((_, Some(r))) = frame_roots.first() {
            tree.roots.push(*r);
        }
        tree.index();
        tree
    }

    /// Computes depth-first order and role/name ordinals.
    fn index(&mut self) {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        let mut seen = vec![false; self.nodes.len()];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            order.push(i);
            stack.extend(self.nodes[i].children.iter().rev().copied());
        }
        let mut counts: std::collections::HashMap<(String, String), usize> =
            std::collections::HashMap::new();
        for &i in &order {
            if self.nodes[i].ignored {
                continue;
            }
            let key = (self.nodes[i].role.clone(), self.nodes[i].name.clone());
            let slot = counts.entry(key).or_insert(0);
            self.nodes[i].ordinal = *slot;
            *slot += 1;
        }
        self.order = order;
    }

    /// Turns the main-frame nodes behind `items` (backend node id and label)
    /// into `clickable` nodes named by the label, unless they already are
    /// controls, headings or live regions.
    pub fn mark_clickable(&mut self, items: &[(i64, String)]) {
        let Some(main) = self.roots.first().map(|&r| self.nodes[r].frame.clone()) else {
            return;
        };
        let by_backend: std::collections::HashMap<i64, usize> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.frame == main && n.backend >= 0)
            .map(|(i, n)| (n.backend, i))
            .collect();
        let mut changed = false;
        for (backend, label) in items {
            let Some(&i) = by_backend.get(backend) else {
                continue;
            };
            let node = &mut self.nodes[i];
            if INTERACTIVE_ROLES.contains(&node.role.to_lowercase().as_str()) {
                continue;
            }
            node.role = CLICKABLE_ROLE.to_string();
            node.name = label.clone();
            node.ignored = false;
            changed = true;
        }
        if changed {
            self.index();
        }
    }

    /// Identity of a node for the ref table.
    pub fn key(&self, idx: usize) -> NodeKey {
        let n = &self.nodes[idx];
        NodeKey {
            loader: n.loader.clone(),
            frame: n.frame.clone(),
            backend: if n.backend >= 0 {
                n.backend
            } else {
                -(idx as i64) - 2
            },
        }
    }

    /// Concatenates the static text below a node, space separated.
    pub fn descendant_text(&self, idx: usize) -> String {
        let mut parts = Vec::new();
        let mut stack: Vec<usize> = self.nodes[idx].children.iter().rev().copied().collect();
        let mut seen = vec![false; self.nodes.len()];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let n = &self.nodes[i];
            if n.role == "StaticText" && !n.name.trim().is_empty() {
                parts.push(n.name.trim().to_string());
            }
            stack.extend(n.children.iter().rev().copied());
        }
        parts.join(" ")
    }

    /// Finds a node by exact raw role (or display role), name and ordinal.
    pub fn locate(&self, role: &str, name: &str, ordinal: usize) -> Option<usize> {
        self.order.iter().copied().find(|&i| {
            let n = &self.nodes[i];
            !n.ignored && n.role == role && n.name == name && n.ordinal == ordinal
        })
    }

    /// Finds the `nth` node whose role matches `role` (case-insensitive,
    /// raw or display form) and whose name matches `name`.
    ///
    /// Without `exact`, the name matches when it contains `name`
    /// case-insensitively; with `exact` it must be equal.
    pub fn find(
        &self,
        role: Option<&str>,
        name: Option<&str>,
        exact: bool,
        nth: usize,
    ) -> Option<usize> {
        let role = role.map(str::to_lowercase);
        let name_lc = name.map(str::to_lowercase);
        self.order
            .iter()
            .copied()
            .filter(|&i| {
                let n = &self.nodes[i];
                if n.ignored || TRANSPARENT_ROLES.contains(&n.role.as_str()) {
                    return false;
                }
                let role_ok = role
                    .as_ref()
                    .is_none_or(|r| n.role.to_lowercase() == *r || display_role(&n.role) == *r);
                let name_ok = match (&name_lc, name) {
                    (Some(lc), Some(raw)) => {
                        if exact {
                            n.name == raw
                        } else {
                            n.name.to_lowercase().contains(lc)
                        }
                    }
                    _ => true,
                };
                role_ok && name_ok
            })
            .nth(nth)
    }
}

/// Returns `scheme://authority` of an absolute http(s) URL, lowercased.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(format!("{scheme}://{}", rest[..end].to_lowercase()))
}

/// Formats a link target: a link to the page itself with a fragment becomes
/// that fragment (`#top`), other same-origin links become paths, others stay
/// full.
pub fn link_target(href: &str, page_url: &str) -> String {
    if let Some((base, fragment)) = href.split_once('#')
        && base == page_url.split('#').next().unwrap_or(page_url)
    {
        return format!("#{fragment}");
    }
    match (origin_of(href), origin_of(page_url)) {
        (Some(a), Some(b)) if a == b => {
            let rest = &href[a.len()..];
            if rest.is_empty() {
                "/".to_string()
            } else if rest.starts_with('/') {
                rest.to_string()
            } else {
                format!("/{rest}")
            }
        }
        _ => href.to_string(),
    }
}

/// Decodes `%XX` escapes of a URL part (invalid sequences stay as they are).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lower-cases `s` and keeps letters and digits only.
fn squash_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a link's target is implied by its name: the last path segment,
/// a query value or the fragment spells the name, ignoring case,
/// punctuation and a trailing `(qualifier)`, or the name is the URL itself.
fn target_adds_nothing(target: &str, name: &str) -> bool {
    let wanted = squash_key(name);
    if wanted.chars().count() < 2 {
        return false;
    }
    let spells = |part: &str| {
        let spelled = percent_decode(part).replace(['_', '-', '+'], " ");
        let bare = spelled.split(" (").next().unwrap_or(&spelled);
        wanted == squash_key(bare) || wanted == squash_key(&spelled)
    };
    let url = target.split_once("://").map_or(target, |(_, rest)| rest);
    if wanted == squash_key(url) {
        return true;
    }
    if let Some(fragment) = target.strip_prefix('#') {
        return spells(fragment);
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or(q)),
        None => (target.split('#').next().unwrap_or(target), ""),
    };
    let segment = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    spells(segment)
        || query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .any(|(_, value)| spells(value))
}

/// The target to print after a link, or `None` when it adds nothing: empty,
/// `#`, a `javascript:` URL, implied by the name, or a same-page `#fragment`
/// on a named link. Longer than [`MAX_TARGET_CHARS`] characters it is cut
/// with `…`.
fn shown_target(target: &str, name: &str) -> Option<String> {
    if target.is_empty()
        || target == "#"
        || target.to_ascii_lowercase().starts_with("javascript:")
        || (target.starts_with('#') && !name.trim().is_empty())
        || target_adds_nothing(target, name)
    {
        return None;
    }
    match target.char_indices().nth(MAX_TARGET_CHARS) {
        Some((i, _)) => Some(format!("{}…", &target[..i])),
        None => Some(target.to_string()),
    }
}

/// Escapes a name for display: collapses whitespace, escapes quotes, truncates.
fn escape_name(name: &str) -> String {
    let collapsed = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, c) in collapsed.chars().enumerate() {
        if i >= MAX_NAME_CHARS {
            out.push('…');
            break;
        }
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}

/// Whether a node produces a line under the given options.
fn keeps(node: &AxNode, opts: SnapshotOptions, parent_name: &str) -> bool {
    if node.ignored || TRANSPARENT_ROLES.contains(&node.role.as_str()) {
        return false;
    }
    if opts.interactive {
        return INTERACTIVE_ROLES.contains(&node.role.to_lowercase().as_str());
    }
    match node.role.as_str() {
        "generic" => !node.name.is_empty(),
        "StaticText" => {
            !node.name.trim().is_empty() && node.name != parent_name && parent_name != LABEL_PARENT
        }
        _ => true,
    }
}

/// Builds the text of one snapshot line; `link` is the target shown after
/// ` -> `, and a `ref_id` of 0 prints no ref.
fn line_text(node: &AxNode, name: &str, depth: usize, ref_id: u32, link: Option<&str>) -> String {
    let mut s = format!("{}- {}", "  ".repeat(depth), display_role(&node.role));
    if !name.is_empty() {
        s.push_str(&format!(" \"{}\"", escape_name(name)));
    }
    if ref_id != 0 {
        s.push_str(&format!(" [ref={}]", format_ref(ref_id)));
    }
    for (k, v) in &node.props {
        let shown = FLAG_PROPS.contains(&k.as_str()) && (v == "false");
        if !shown {
            s.push_str(&format!(" [{k}={v}]"));
        }
    }
    if let Some(v) = &node.value {
        s.push_str(&format!(" [value=\"{}\"]", escape_name(v)));
    }
    if let Some(l) = link {
        s.push_str(&format!(" -> {l}"));
    }
    s
}

/// The full target of a link node in interactive mode, as
/// [`link_target`] formats it.
fn link_of(node: &AxNode, opts: SnapshotOptions, page_url: &str) -> Option<String> {
    if !opts.interactive || node.role != "link" {
        return None;
    }
    node.href.as_deref().map(|h| link_target(h, page_url))
}

/// Renders the tree into snapshot lines, assigning refs from `refs`.
///
/// Full mode keeps every non-ignored node except layout-only wrappers;
/// interactive mode keeps controls, clickable elements and headings, mints
/// refs for those only (live regions carry none) and appends link targets
/// unless they add nothing. Children of dropped nodes are re-parented to the
/// nearest kept ancestor.
pub fn render(
    tree: &AxTree,
    refs: &mut RefTable,
    opts: SnapshotOptions,
    page_url: &str,
) -> Rendered {
    let mut out = Rendered {
        lines: Vec::new(),
        url: page_url.to_string(),
        opts,
    };
    let mut stack: Vec<(usize, usize, String)> = tree
        .roots
        .iter()
        .rev()
        .map(|&r| (r, 0, String::new()))
        .collect();
    let mut seen = vec![false; tree.nodes.len()];
    let mut previous_link: Option<String> = None;
    let mut after_link = false;
    while let Some((idx, depth, parent_name)) = stack.pop() {
        if std::mem::replace(&mut seen[idx], true) {
            continue;
        }
        let node = &tree.nodes[idx];
        if node.role == "InlineTextBox" {
            continue;
        }
        if keeps(node, opts, &parent_name) {
            if opts.max_depth.is_some_and(|m| depth > m) {
                continue;
            }
            let target = link_of(node, opts, page_url);
            let repeats = target.is_some() && target == previous_link;
            if repeats && after_link && node.name.trim().is_empty() {
                for &c in node.children.iter().rev() {
                    stack.push((c, depth, parent_name.clone()));
                }
                continue;
            }
            let announces = opts.interactive && LIVE_ROLES.contains(&node.role.as_str());
            let ref_id = if announces {
                0
            } else {
                refs.assign(tree.key(idx), &node.role, &node.name, node.ordinal)
            };
            let shown = if announces && node.name.is_empty() {
                tree.descendant_text(idx)
            } else {
                node.name.clone()
            };
            let link = match &target {
                Some(t) if !repeats => shown_target(t, &node.name),
                _ => None,
            };
            out.lines.push(Line {
                depth,
                ref_id,
                role: display_role(&node.role),
                frame: node.frame.clone(),
                text: line_text(node, &shown, depth, ref_id, link.as_deref()),
            });
            after_link = target.is_some();
            if target.is_some() {
                previous_link = target;
            }
            for &c in node.children.iter().rev() {
                stack.push((c, depth + 1, node.name.clone()));
            }
        } else {
            let inherited = if node.role == "LabelText" {
                LABEL_PARENT.to_string()
            } else {
                parent_name.clone()
            };
            for &c in node.children.iter().rev() {
                stack.push((c, depth, inherited.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Builds one canned AX node.
    fn node(id: &str, parent: Option<&str>, role: &str, name: &str, kids: &[&str]) -> Value {
        let mut v = json!({
            "nodeId": id,
            "ignored": false,
            "role": {"type": "role", "value": role},
            "name": {"type": "string", "value": name},
            "childIds": kids,
            "backendDOMNodeId": id.parse::<i64>().unwrap() + 100,
        });
        if let Some(p) = parent {
            v["parentId"] = json!(p);
        }
        v
    }

    /// A canned page with a heading, paragraph, nav link and a button.
    fn canned() -> AxTree {
        let mut link = node("4", Some("3"), "link", "Docs", &["5"]);
        link["properties"] = json!([
            {"name": "url", "value": {"type": "string", "value": "http://h:1/docs"}}
        ]);
        let mut ext = node("7", Some("3"), "link", "Ext", &[]);
        ext["properties"] = json!([
            {"name": "url", "value": {"type": "string", "value": "https://other.example/x"}}
        ]);
        let mut button = node("8", Some("1"), "button", "Go", &["9"]);
        button["properties"] = json!([
            {"name": "disabled", "value": {"type": "boolean", "value": true}}
        ]);
        let nodes = json!([
            node("1", None, "RootWebArea", "Title", &["2", "3", "6", "8"]),
            node("2", Some("1"), "heading", "Hello", &[]),
            node("3", Some("1"), "generic", "", &["4", "7"]),
            link,
            node("5", Some("4"), "StaticText", "Docs", &[]),
            node("6", Some("1"), "StaticText", "Some text", &[]),
            ext,
            button,
            node("9", Some("8"), "StaticText", "Go", &[]),
        ]);
        let frame = FrameAx {
            frame_id: "F".into(),
            loader_id: "L".into(),
            parent_frame: None,
            owner_backend: None,
            nodes,
        };
        AxTree::build(&[frame], "http://h:1/page.html")
    }

    /// Renders a tree with fresh refs.
    fn render_fresh(tree: &AxTree, opts: SnapshotOptions) -> String {
        let mut refs = RefTable::new();
        refs.sync_main_loader("L");
        render(tree, &mut refs, opts, &tree.page_url).text()
    }

    /// Full mode keeps text, drops unnamed generics and duplicate static text.
    #[test]
    fn full_render() {
        let out = render_fresh(&canned(), SnapshotOptions::default());
        let expected = [
            "- document \"Title\" [ref=e1]",
            "  - heading \"Hello\" [ref=e2]",
            "  - link \"Docs\" [ref=e3]",
            "  - link \"Ext\" [ref=e4]",
            "  - text \"Some text\" [ref=e5]",
            "  - button \"Go\" [ref=e6] [disabled=true]",
        ]
        .join("\n");
        assert_eq!(out, expected);
    }

    /// Interactive mode flattens, drops text and shows link targets.
    #[test]
    fn interactive_render() {
        let out = render_fresh(
            &canned(),
            SnapshotOptions {
                interactive: true,
                max_depth: None,
            },
        );
        let expected = [
            "- heading \"Hello\" [ref=e1]",
            "- link \"Docs\" [ref=e2]",
            "- link \"Ext\" [ref=e3] -> https://other.example/x",
            "- button \"Go\" [ref=e4] [disabled=true]",
        ]
        .join("\n");
        assert_eq!(out, expected);
    }

    /// The depth limit hides deeper lines.
    #[test]
    fn depth_limit() {
        let out = render_fresh(
            &canned(),
            SnapshotOptions {
                interactive: false,
                max_depth: Some(0),
            },
        );
        assert_eq!(out, "- document \"Title\" [ref=e1]");
    }

    /// Same-origin links become paths, others stay absolute.
    #[test]
    fn link_targets() {
        assert_eq!(link_target("http://h:1/a?b#c", "http://h:1/x"), "/a?b#c");
        assert_eq!(link_target("http://h:1", "http://h:1/x"), "/");
        assert_eq!(link_target("http://h:2/a", "http://h:1/x"), "http://h:2/a");
        assert_eq!(link_target("mailto:a@b", "http://h:1/x"), "mailto:a@b");
    }

    /// Ordinals count same role and name in tree order.
    #[test]
    fn ordinals_and_find() {
        let nodes = json!([
            node("1", None, "RootWebArea", "T", &["2", "3"]),
            node("2", Some("1"), "button", "Go", &[]),
            node("3", Some("1"), "button", "Go", &[]),
        ]);
        let tree = AxTree::build(
            &[FrameAx {
                frame_id: "F".into(),
                loader_id: "L".into(),
                parent_frame: None,
                owner_backend: None,
                nodes,
            }],
            "http://h/",
        );
        assert_eq!(tree.locate("button", "Go", 1), Some(2));
        assert_eq!(tree.find(Some("Button"), Some("go"), false, 1), Some(2));
        assert_eq!(tree.find(Some("button"), Some("go"), true, 0), None);
    }

    /// Names are escaped and truncated.
    #[test]
    fn name_escaping() {
        assert_eq!(escape_name("a \"b\"\n c"), "a \\\"b\\\" c");
        assert!(escape_name(&"x".repeat(500)).ends_with('…'));
    }

    /// Targets that add nothing are not printed: empty, `#`, scripts,
    /// same-page anchors of named links, and URLs that spell the name.
    #[test]
    fn useless_targets_are_dropped() {
        assert_eq!(link_target("http://h/x#top", "http://h/x"), "#top");
        assert_eq!(shown_target("#", "Top"), None);
        assert_eq!(shown_target("", "Top"), None);
        assert_eq!(shown_target("JavaScript:void(0)", "Run"), None);
        assert_eq!(shown_target("#cite_note-3", "[3]"), None);
        assert_eq!(
            shown_target("#cite_note-3", ""),
            Some("#cite_note-3".into())
        );
        assert_eq!(shown_target("/wiki/Memory_safety", "memory safety"), None);
        assert_eq!(
            shown_target("/wiki/Concurrency_(computer_science)", "Concurrency"),
            None
        );
        assert_eq!(shown_target("/wiki/Caf%C3%A9", "Café"), None);
        assert_eq!(shown_target("/user?id=grej", "grej"), None);
        assert_eq!(
            shown_target("/from?site=github.com/the-shop", "github.com/the-shop"),
            None
        );
        assert_eq!(shown_target("https://example.org/a", "example.org/a"), None);
        assert_eq!(
            shown_target("/wiki/Special:Search", "Search"),
            Some("/wiki/Special:Search".into())
        );
        assert_eq!(shown_target("/x", "a"), Some("/x".into()));
    }

    /// Long targets are cut at 80 characters.
    #[test]
    fn long_targets_are_cut() {
        let long = format!("/{}", "p".repeat(200));
        let shown = shown_target(&long, "link").unwrap();
        assert_eq!(shown.chars().count(), MAX_TARGET_CHARS + 1);
        assert!(shown.ends_with('…'));
    }

    /// A tree with clickable marks: matching nodes with roles that are not
    /// controls become `clickable` and take the label as name.
    #[test]
    fn clickable_marking() {
        let mut raw = vec![
            node("1", None, "RootWebArea", "T", &["2", "3", "4"]),
            node("2", Some("1"), "generic", "", &[]),
            node("3", Some("1"), "button", "Real", &[]),
            node("4", Some("1"), "generic", "", &[]),
        ];
        for (i, n) in raw.iter_mut().enumerate() {
            n["backendDOMNodeId"] = json!(100 + i as i64);
        }
        let mut tree = AxTree::build(
            &[FrameAx {
                frame_id: "F".into(),
                loader_id: "L".into(),
                parent_frame: None,
                owner_backend: None,
                nodes: json!(raw),
            }],
            "http://h/",
        );
        tree.mark_clickable(&[
            (101, "Buy".into()),
            (102, "Ignored".into()),
            (999, "Gone".into()),
        ]);
        let mut refs = RefTable::new();
        refs.sync_main_loader("L");
        let opts = SnapshotOptions {
            interactive: true,
            max_depth: None,
        };
        let text = render(&tree, &mut refs, opts, "http://h/").text();
        assert_eq!(
            text,
            "- clickable \"Buy\" [ref=e1]\n- button \"Real\" [ref=e2]"
        );
        assert_eq!(tree.find(Some("clickable"), Some("buy"), false, 0), Some(1));
    }

    /// Interactive snapshots mint no ref for live regions.
    #[test]
    fn live_regions_have_no_ref() {
        let nodes = json!([
            node("1", None, "RootWebArea", "T", &["2", "3"]),
            node("2", Some("1"), "alert", "Oops", &[]),
            node("3", Some("1"), "button", "Go", &[]),
        ]);
        let tree = AxTree::build(
            &[FrameAx {
                frame_id: "F".into(),
                loader_id: "L".into(),
                parent_frame: None,
                owner_backend: None,
                nodes,
            }],
            "http://h/",
        );
        let mut refs = RefTable::new();
        refs.sync_main_loader("L");
        let opts = SnapshotOptions {
            interactive: true,
            max_depth: None,
        };
        let out = render(&tree, &mut refs, opts, "http://h/");
        assert_eq!(out.text(), "- alert \"Oops\"\n- button \"Go\" [ref=e1]");
        assert_eq!(out.lines[0].ref_id, 0);
    }
}
