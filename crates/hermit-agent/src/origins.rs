//! The restriction of agents to allowed origins.
//!
//! With the restriction off, any address is allowed. With it on, agents may
//! take pages only to `localhost`, `127.0.0.1` and `[::1]` on any port and to
//! the origins listed with [`ToolSet::set_origins`](crate::ToolSet::set_origins);
//! a listed entry without a scheme (`example.com`) stands for either scheme on
//! its usual port. Until a setting arrives nothing is restricted.
//!
//! The restriction holds for navigation (a link, a redirect, a new window, a
//! frame) while a tool of an agent runs on the page and for a grace period
//! after the last one ends, because a script or timer the tool set off can
//! navigate just after it returned. It holds for what a script fetches only
//! while a scripting tool runs and for the same grace period. Page loads
//! (scripts, images, fonts, stylesheets, media) are never held.

use std::collections::HashMap;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::cdp::lock;
use crate::gate;
use crate::page::Page;

/// How long after a tool ends the guards still apply.
pub(crate) const GRACE: Duration = Duration::from_secs(5);

/// The tools that can make the page run script of the agent's choosing, which
/// is why requests made by script are watched while they run.
const SCRIPTING: [&str; 3] = ["evaluate", "run", "cdp"];

/// The kinds of request a page's script makes itself, in lower case, which are
/// the ones held while a script an agent wrote may run.
const SCRIPT_REQUESTS: [&str; 8] = [
    "xhr",
    "ping",
    "websocket",
    "cspreport",
    "cspviolationreport",
    "other",
    "fetch",
    "eventsource",
];

/// The hosts that are always allowed, whatever was listed.
const LOCAL: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// The refusal for an address that is not a web address.
const ONLY_WEB: &str = "Only http and https addresses can be opened.";

/// The parts of an address the restriction looks at.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Parsed {
    /// The scheme in lower case.
    scheme: String,
    /// The host in lower case, with brackets around an IPv6 address; nothing
    /// for an address without an authority.
    host: Option<String>,
    /// The port, nothing when it is the scheme's usual one.
    port: Option<u16>,
    /// Whether the authority carries a login.
    login: bool,
}

/// The usual port of a scheme the restriction knows.
fn usual_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

/// Reads the scheme, host and port of `url`; nothing when it cannot be read.
fn parse(url: &str) -> Option<Parsed> {
    let (scheme, rest) = url.trim().split_once(':')?;
    let mut letters = scheme.chars();
    let valid = letters.next().is_some_and(|c| c.is_ascii_alphabetic())
        && letters.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let Some(after) = rest.strip_prefix("//") else {
        return Some(Parsed {
            scheme,
            host: None,
            port: None,
            login: false,
        });
    };
    let end = after.find(['/', '?', '#', '\\']).unwrap_or(after.len());
    let authority = &after[..end];
    let (login, hostport) = match authority.rsplit_once('@') {
        Some((_, hostport)) => (true, hostport),
        None => (false, authority),
    };
    let (host, tail) = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        (&hostport[..=close], &hostport[close + 1..])
    } else {
        match hostport.rsplit_once(':') {
            Some((host, _)) => (host, &hostport[host.len()..]),
            None => (hostport, ""),
        }
    };
    let port = match tail.strip_prefix(':') {
        None if tail.is_empty() => None,
        None => return None,
        Some("") => None,
        Some(digits) => Some(digits.parse::<u16>().ok()?),
    };
    let port = port.filter(|port| usual_port(&scheme) != Some(*port));
    Some(Parsed {
        scheme,
        host: Some(host.to_ascii_lowercase()).filter(|host| !host.is_empty()),
        port,
        login,
    })
}

/// One origin that was allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Allowed {
    /// Its scheme: `http` or `https`.
    scheme: String,
    /// Its host, lower case, with brackets around an IPv6 address.
    host: String,
    /// Its port, nothing for the scheme's usual one.
    port: Option<u16>,
}

/// The origins one entry of the list stands for: with a scheme, that origin;
/// without, the host and port under both `http` and `https`. Nothing when the
/// entry is not a web address.
fn parse_entry(line: &str) -> Vec<Allowed> {
    let text = line.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let candidates = if text.contains("://") {
        vec![text.to_string()]
    } else {
        vec![format!("http://{text}"), format!("https://{text}")]
    };
    candidates
        .iter()
        .filter_map(|candidate| parse(candidate))
        .filter(|parsed| matches!(parsed.scheme.as_str(), "http" | "https") && !parsed.login)
        .filter_map(|parsed| {
            Some(Allowed {
                host: parsed.host?,
                scheme: parsed.scheme,
                port: parsed.port,
            })
        })
        .collect()
}

/// The rules: whether agents are held to local addresses and a list.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    /// Whether the restriction is on.
    restrict: bool,
    /// The origins that were added.
    allowed: Vec<Allowed>,
}

impl Rules {
    /// Rules that restrict, or not, to local addresses and `origins`.
    pub(crate) fn new(restrict: bool, origins: &[String]) -> Rules {
        Rules {
            restrict,
            allowed: origins.iter().flat_map(|line| parse_entry(line)).collect(),
        }
    }

    /// Why an agent may not send a page to `url`; nothing when it may: a web
    /// address or the blank page, and with the restriction on, one of a local
    /// host or the list.
    pub(crate) fn may_open(&self, url: &str) -> Option<String> {
        if url == "about:blank" {
            return None;
        }
        let address = match parse(url) {
            Some(address) if matches!(address.scheme.as_str(), "http" | "https") => address,
            _ => return Some(ONLY_WEB.to_string()),
        };
        let Some(host) = address.host.as_deref() else {
            return Some(ONLY_WEB.to_string());
        };
        if !self.restrict || LOCAL.contains(&host) {
            return None;
        }
        let listed = self.allowed.iter().any(|entry| {
            entry.scheme == address.scheme && entry.host == host && entry.port == address.port
        });
        if listed {
            return None;
        }
        let port = address.port.map(|p| format!(":{p}")).unwrap_or_default();
        Some(format!(
            "Blocked: {}://{host}{port} is not an origin agents may open. Agent browsing is restricted to localhost, 127.0.0.1, [::1] and the origins the reader added in the browser settings. Ask the reader to add the origin there, or to turn the restriction off.",
            address.scheme
        ))
    }

    /// Why a request a script makes may not go to `url`; nothing when it may.
    /// `ws` and `wss` count as `http` and `https`.
    pub(crate) fn refuse_request(&self, url: &str) -> Option<String> {
        let Some(address) = parse(url) else {
            return Some(
                "Blocked: a script made a request to an address that could not be read."
                    .to_string(),
            );
        };
        let scheme = address.scheme.as_str();
        if ["data", "blob", "about", "chrome-extension", "devtools"].contains(&scheme) {
            return None;
        }
        let web = match scheme {
            "ws" => "http",
            "wss" => "https",
            other => other,
        };
        let port = address.port.map(|p| format!(":{p}")).unwrap_or_default();
        let host = address.host.unwrap_or_default();
        self.may_open(&format!("{web}://{host}{port}/"))
            .map(|text| {
                text.replace(
                    "is not an origin agents may open",
                    "is not an origin agents may reach from a script",
                )
            })
    }
}

/// Whether `ended` is within the grace period before `now`.
fn within_grace(ended: Option<Instant>, now: Instant) -> bool {
    ended.is_some_and(|at| now.saturating_duration_since(at) < GRACE)
}

/// The restriction state of one page.
#[derive(Clone, Debug, Default)]
pub(crate) struct Restriction {
    /// How many tools of agents run against the page.
    tools: u32,
    /// How many scripting tools run against the page.
    evaluations: u32,
    /// When the last tool ended.
    tool_ended: Option<Instant>,
    /// When the last scripting tool ended.
    evaluation_ended: Option<Instant>,
    /// What was refused and has not yet been told to the agent.
    refused: Option<String>,
}

impl Restriction {
    /// Notes that the tool `tool` starts.
    fn start(&mut self, tool: &str) {
        self.tools += 1;
        if SCRIPTING.contains(&tool) {
            self.evaluations += 1;
        }
    }

    /// Notes that the tool `tool` ended at `now`.
    fn end(&mut self, tool: &str, now: Instant) {
        self.tools = self.tools.saturating_sub(1);
        self.tool_ended = Some(now);
        if SCRIPTING.contains(&tool) {
            self.evaluations = self.evaluations.saturating_sub(1);
            self.evaluation_ended = Some(now);
        }
    }

    /// Whether a tool runs or ended a moment ago, so what the page does now
    /// may be the agent's doing.
    fn recent(&self, now: Instant) -> bool {
        self.tools > 0 || within_grace(self.tool_ended, now)
    }

    /// Whether a script an agent evaluated may still be running.
    fn scripted(&self, now: Instant) -> bool {
        self.evaluations > 0 || within_grace(self.evaluation_ended, now)
    }

    /// Checks an address the page is about to navigate to; `frame` says a
    /// frame inside the page goes there, not the page itself. Gives why it may
    /// not, which is kept for the agent's next answer.
    fn guard(&mut self, rules: &Rules, url: &str, frame: bool, now: Instant) -> Option<String> {
        if !rules.restrict || !self.recent(now) {
            return None;
        }
        if frame && (url == "about:srcdoc" || url == "about:blank") {
            return None;
        }
        let refusal = rules.may_open(url);
        if refusal.is_some() {
            self.refused.clone_from(&refusal);
        }
        refusal
    }

    /// Checks a request of kind `kind` the page is about to make; gives why
    /// it is refused, which is kept for the agent's next answer.
    fn guard_request(
        &mut self,
        rules: &Rules,
        url: &str,
        kind: &str,
        now: Instant,
    ) -> Option<String> {
        let lower = kind.to_lowercase();
        if !rules.restrict || !self.scripted(now) || !SCRIPT_REQUESTS.contains(&lower.as_str()) {
            return None;
        }
        let refusal = rules.refuse_request(url);
        if refusal.is_some() {
            self.refused.clone_from(&refusal);
        }
        refusal
    }
}

/// Which addresses agents may take pages to, and what each page was refused.
#[derive(Default)]
pub(crate) struct Policy {
    /// The rules.
    rules: RwLock<Rules>,
    /// The restriction state of the pages, by page id.
    pages: Mutex<HashMap<String, Restriction>>,
    /// How many calls of agents run on each page, by page id, restricted or not.
    calls: Mutex<HashMap<String, u32>>,
}

impl Policy {
    /// Sets the restriction and the list of origins.
    pub(crate) fn set(&self, restrict: bool, origins: &[String]) {
        *self
            .rules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Rules::new(restrict, origins);
    }

    /// A copy of the rules.
    fn rules(&self) -> Rules {
        self.rules
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether agents are restricted.
    pub(crate) fn restricted(&self) -> bool {
        self.rules
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restrict
    }

    /// Why an agent may not open `url`; nothing when it may or nothing is
    /// restricted.
    pub(crate) fn refuse_open(&self, url: &str) -> Option<String> {
        let rules = self.rules();
        if rules.restrict {
            rules.may_open(url)
        } else {
            None
        }
    }

    /// Notes that a call of an agent starts on `page`.
    pub(crate) fn enter(&self, page: &str) {
        *lock(&self.calls).entry(page.to_string()).or_default() += 1;
    }

    /// Notes that a call of an agent ended on `page`.
    pub(crate) fn leave(&self, page: &str) {
        let mut calls = lock(&self.calls);
        if let Some(count) = calls.get_mut(page) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                calls.remove(page);
            }
        }
    }

    /// Whether a call of an agent runs on `page` now.
    pub(crate) fn busy(&self, page: &str) -> bool {
        lock(&self.calls).contains_key(page)
    }

    /// Notes that the tool `tool` starts on `page`.
    pub(crate) fn begin(&self, page: &str, tool: &str) {
        lock(&self.pages)
            .entry(page.to_string())
            .or_default()
            .start(tool);
    }

    /// Notes that the tool `tool` ended on `page`.
    pub(crate) fn finish(&self, page: &str, tool: &str) {
        let now = Instant::now();
        lock(&self.pages)
            .entry(page.to_string())
            .or_default()
            .end(tool, now);
    }

    /// Checks an address `page` is about to navigate to; gives the refusal.
    pub(crate) fn guard(&self, page: &str, url: &str, frame: bool) -> Option<String> {
        let rules = self.rules();
        let now = Instant::now();
        lock(&self.pages)
            .entry(page.to_string())
            .or_default()
            .guard(&rules, url, frame, now)
    }

    /// Checks a request of kind `kind` `page` is about to make; gives the
    /// refusal.
    pub(crate) fn guard_request(&self, page: &str, url: &str, kind: &str) -> Option<String> {
        let rules = self.rules();
        let now = Instant::now();
        lock(&self.pages)
            .entry(page.to_string())
            .or_default()
            .guard_request(&rules, url, kind, now)
    }

    /// Takes what was refused on `page`, so it is told once.
    pub(crate) fn take_refusal(&self, page: &str) -> Option<String> {
        lock(&self.pages).get_mut(page)?.refused.take()
    }

    /// Whether `page` has neither a tool running nor one that ended within
    /// the grace period.
    pub(crate) fn idle(&self, page: &str, now: Instant) -> bool {
        lock(&self.pages)
            .get(page)
            .is_none_or(|restriction| !restriction.recent(now))
    }

    /// Whether a script of an agent may run on `page`, which decides what the
    /// request gate holds.
    pub(crate) fn scripted(&self, page: &str) -> bool {
        let now = Instant::now();
        lock(&self.pages)
            .get(page)
            .is_some_and(|restriction| restriction.scripted(now))
    }

    /// Stops counting `page`, as when it closes.
    pub(crate) fn forget(&self, page: &str) {
        lock(&self.pages).remove(page);
        lock(&self.calls).remove(page);
    }
}

/// Starts holding the navigation and script requests of `page`, just
/// attached, to the policy.
pub(crate) async fn start(page: &Page) {
    gate::listen(page);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With nothing restricted any web address opens; others never do.
    #[test]
    fn open_unless_restricted() {
        let rules = Rules::new(false, &[]);
        assert_eq!(rules.may_open("https://x.dev/"), None);
        assert_eq!(rules.may_open("about:blank"), None);
        assert!(rules.may_open("file:///etc/passwd").is_some());
    }

    /// Local hosts and listed origins pass; schemeless entries mean both schemes on usual ports.
    #[test]
    fn restricted_origins() {
        let rules = Rules::new(
            true,
            &[
                "example.com".to_string(),
                "https://app.test:8443".to_string(),
            ],
        );
        assert_eq!(rules.may_open("http://localhost:3000/a"), None);
        assert_eq!(rules.may_open("http://[::1]:9/"), None);
        assert_eq!(rules.may_open("http://127.0.0.1/"), None);
        assert_eq!(rules.may_open("https://example.com/p"), None);
        assert_eq!(rules.may_open("http://example.com:80/p"), None);
        assert_eq!(rules.may_open("https://app.test:8443/"), None);
        assert!(rules.may_open("https://example.com:444/").is_some());
        assert!(rules.may_open("https://app.test/").is_some());
        assert!(rules.may_open("https://x.dev/").is_some());
    }

    /// A refusal names the origin.
    #[test]
    fn refusal_names_origin() {
        let rules = Rules::new(true, &[]);
        let text = rules.may_open("http://evil.test:81/p").unwrap_or_default();
        assert!(text.starts_with("Blocked: http://evil.test:81 is not an origin agents may open."));
    }

    /// Requests to unlisted hosts are refused with the script wording; data addresses pass.
    #[test]
    fn refuses_script_requests() {
        let rules = Rules::new(true, &["example.com".to_string()]);
        assert_eq!(rules.refuse_request("data:text/plain,hi"), None);
        assert!(
            rules
                .refuse_request("not a url")
                .is_some_and(|text| text.contains("could not be read"))
        );
        assert_eq!(rules.refuse_request("wss://example.com/socket"), None);
        assert!(
            rules
                .refuse_request("https://x.dev/")
                .is_some_and(|text| text.contains("reach from a script"))
        );
    }

    /// The grace period follows the end of a tool; plain tools are not scripted.
    #[test]
    fn grace_period() {
        let begin = Instant::now();
        let mut page = Restriction::default();
        assert!(!page.recent(begin));
        page.start("evaluate");
        assert!(page.recent(begin) && page.scripted(begin));
        page.end("evaluate", begin);
        assert!(page.recent(begin + Duration::from_secs(4)));
        assert!(!page.recent(begin + Duration::from_secs(6)));
        assert!(!page.scripted(begin + Duration::from_secs(6)));
        page.start("click");
        assert!(!page.scripted(begin + Duration::from_secs(60)));
    }

    /// Navigation is guarded only around tools; a refusal is told once; sets frames apart.
    #[test]
    fn guards_around_tools() {
        let policy = Policy::default();
        policy.set(true, &[]);
        assert_eq!(policy.guard("p", "https://x.dev/", false), None);
        policy.begin("p", "click");
        assert!(policy.guard("p", "https://x.dev/", false).is_some());
        assert_eq!(policy.guard("p", "about:blank", true), None);
        assert_eq!(policy.guard_request("p", "https://x.dev/", "XHR"), None);
        assert!(policy.take_refusal("p").is_some());
        assert_eq!(policy.take_refusal("p"), None);
        policy.finish("p", "click");
        assert!(!policy.idle("p", Instant::now()));
        policy.forget("p");
        assert!(policy.idle("p", Instant::now()));
    }
}
