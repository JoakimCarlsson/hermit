//! The reading and input tools: grep, read, evaluate, check, click at
//! coordinates, drag, upload and pdf, through the tool layer and the sandbox.

mod common;

use common::{Env, ref_in, scratch_dir, unfenced};
use hermit_agent::tools::estimate_tokens;
use hermit_agent::{Error, RunOptions, ToolOptions, ToolSet, run};
use serde_json::json;

/// Every response ends with a footer matching its token estimate.
fn check_tokens(text: &str, tokens: usize) {
    assert_eq!(tokens, estimate_tokens(text), "{text}");
}

/// A tool set on a fresh tab with the fixture loaded.
async fn tools_at(fixture: &str) -> (Env, ToolSet) {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    tools
        .call("navigate", json!({"url": env.url(fixture), "diff": "none"}))
        .await
        .unwrap();
    (env, tools)
}

/// `grep` over the snapshot returns full-tree lines with refs that can be
/// acted on, and leaves the diff baseline alone.
#[tokio::test(flavor = "multi_thread")]
async fn grep_snapshot_lines_carry_usable_refs() {
    let (env, tools) = tools_at("login.html").await;
    let nav = tools.call("snapshot", json!({})).await.unwrap();
    assert!(!nav.text.contains("- document"), "{}", nav.text);
    let hit = tools
        .call("grep", json!({"pattern": "button .log in."}))
        .await
        .unwrap();
    check_tokens(&hit.text, hit.tokens);
    assert!(
        unfenced(&hit.text).starts_with("- button \"Log in\" [ref=e"),
        "{}",
        hit.text
    );
    let submit = ref_in(&hit.text, "button \"Log in\"");
    let all = tools
        .call("grep", json!({"pattern": "heading|textbox"}))
        .await
        .unwrap();
    assert!(all.text.contains("heading \"Sign in\""), "{}", all.text);
    assert!(all.text.contains("textbox \"Username\""), "{}", all.text);
    let text_only = tools
        .call("grep", json!({"pattern": "^- heading", "over": "snapshot"}))
        .await
        .unwrap();
    assert!(
        text_only.text.contains("- heading \"Sign in\""),
        "{}",
        text_only.text
    );
    let clicked = tools.call("click", json!({"ref": submit})).await.unwrap();
    assert!(clicked.text.contains("ok: clicked"), "{}", clicked.text);
    assert!(
        !clicked.text.contains("- document"),
        "grep must not switch the page to full diffs: {}",
        clicked.text
    );
    env.close().await;
}

/// `grep` over text, the limit, long-line cutting, no match and bad patterns.
#[tokio::test(flavor = "multi_thread")]
async fn grep_text_limit_and_errors() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let page = "data:text/html,<body><script>for(let i=0;i<250;i++){const p=document.createElement('p');p.textContent='row '+i+(i==7?' '+'x'.repeat(500):'');document.body.appendChild(p)}</script></body>";
    tools
        .call("navigate", json!({"url": page, "diff": "none"}))
        .await
        .unwrap();
    let default = tools
        .call("grep", json!({"pattern": "^row", "over": "text"}))
        .await
        .unwrap();
    let default_text = unfenced(&default.text);
    let lines: Vec<&str> = default_text.lines().collect();
    assert_eq!(lines.len(), 102, "{}", default.text);
    assert_eq!(lines[0], "row 0");
    assert!(
        lines[100].starts_with("… 150 more matches"),
        "{}",
        lines[100]
    );
    let limited = tools
        .call(
            "grep",
            json!({"pattern": "row 7", "over": "text", "limit": 1}),
        )
        .await
        .unwrap();
    let limited_text = unfenced(&limited.text);
    let first = limited_text.lines().next().unwrap();
    assert_eq!(first.chars().count(), 301, "{first}");
    assert!(first.ends_with('…'));
    let none = tools
        .call("grep", json!({"pattern": "zzz", "over": "text"}))
        .await
        .unwrap();
    assert!(
        unfenced(&none.text).starts_with("no match"),
        "{}",
        none.text
    );
    for bad in [
        json!({"pattern": "("}),
        json!({"pattern": "a", "over": "dom"}),
        json!({}),
    ] {
        assert!(matches!(
            tools.call("grep", bad).await,
            Err(Error::InvalidArgument(_))
        ));
    }
    env.close().await;
}

/// `read` gives text, simple markdown and a link list; selector and
/// `max_chars` narrow it; hidden and script text never shows.
#[tokio::test(flavor = "multi_thread")]
async fn read_formats() {
    let (env, tools) = tools_at("article.html").await;
    let text = tools.call("read", json!({})).await.unwrap();
    check_tokens(&text.text, text.tokens);
    assert!(text.text.contains("The Article"), "{}", text.text);
    assert!(text.text.contains("apple"), "{}", text.text);
    for secret in ["HIDDEN-TEXT", "SCRIPT-TEXT", "NOSCRIPT-TEXT"] {
        assert!(!text.text.contains(secret), "{}", text.text);
    }
    let md = tools
        .call("read", json!({"format": "markdown"}))
        .await
        .unwrap();
    let md_text = unfenced(&md.text);
    let body = &md_text;
    assert!(body.contains("# The Article"), "{body}");
    assert!(body.contains("## List"), "{body}");
    assert!(
        body.contains("**bold**") && body.contains("*italic*") && body.contains("`code`"),
        "{body}"
    );
    assert!(body.contains("[documentation](/docs.html)"), "{body}");
    assert!(
        body.contains("[external site](https://example.org/ext?q=1)"),
        "{body}"
    );
    assert!(
        body.contains("empty target") && !body.contains("(#)"),
        "{body}"
    );
    assert!(!body.contains("javascript:"), "{body}");
    assert!(body.contains("- alpha"), "{body}");
    assert!(body.contains("  - nested"), "{body}");
    assert!(
        body.contains("1. first") && body.contains("2. second"),
        "{body}"
    );
    assert!(body.contains("```\nline one\nline two\n```"), "{body}");
    assert!(
        body.contains("| Name | Qty |") && body.contains("| apple | 3 |"),
        "{body}"
    );
    for secret in ["HIDDEN-TEXT", "SCRIPT-TEXT", "NOSCRIPT-TEXT"] {
        assert!(!body.contains(secret), "{body}");
    }
    let links = tools
        .call("read", json!({"format": "links"}))
        .await
        .unwrap();
    assert!(
        links.text.contains("- Home -> /basic.html"),
        "{}",
        links.text
    );
    assert!(
        links
            .text
            .contains("- external site -> https://example.org/ext?q=1"),
        "{}",
        links.text
    );
    assert!(!links.text.contains("empty target"), "{}", links.text);
    let side = tools
        .call("read", json!({"selector": "#side", "format": "markdown"}))
        .await
        .unwrap();
    assert!(
        unfenced(&side.text).starts_with("Side note\n[~"),
        "{}",
        side.text
    );
    let cut = tools.call("read", json!({"max_chars": 10})).await.unwrap();
    assert!(cut.text.contains("… cut at 10 characters"), "{}", cut.text);
    let missing = tools.call("read", json!({"selector": "#nope"})).await;
    assert!(matches!(missing, Err(Error::Page(_))));
    assert!(matches!(
        tools.call("read", json!({"format": "html"})).await,
        Err(Error::InvalidArgument(_))
    ));
    env.close().await;
}

/// Large `read` content is cut at 15 KB with the rest stored.
#[tokio::test(flavor = "multi_thread")]
async fn read_overflow_is_stored() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let page = "data:text/html,<body><script>for(let i=0;i<2000;i++){const p=document.createElement('p');p.textContent='paragraph number '+i;document.body.appendChild(p)}</script></body>";
    tools
        .call("navigate", json!({"url": page, "diff": "none"}))
        .await
        .unwrap();
    let r = tools.call("read", json!({})).await.unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(r.text.len() < 16_500, "{} bytes", r.text.len());
    assert!(r.text.contains("paragraph number 0"));
    assert!(!r.text.contains("paragraph number 1999"));
    assert!(
        r.text.contains("output stored as out-1"),
        "{}",
        &r.text[r.text.len() - 300..]
    );
    let rest = tools
        .call("read_output", json!({"id": "out-1", "offset": 15000}))
        .await
        .unwrap();
    assert!(rest.text.contains("paragraph number"), "{}", rest.text);
    env.close().await;
}

/// `evaluate` returns JSON, reports exceptions and caps big results.
#[tokio::test(flavor = "multi_thread")]
async fn evaluate_returns_json() {
    let (env, tools) = tools_at("basic.html").await;
    let r = tools
        .call(
            "evaluate",
            json!({"js": "({title: document.title, n: [1,2,3].length})"}),
        )
        .await
        .unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(
        unfenced(&r.text).starts_with("{\"n\":3,\"title\":\"Basic\"}\n[~"),
        "{}",
        r.text
    );
    let promised = tools
        .call("evaluate", json!({"js": "Promise.resolve('later')"}))
        .await
        .unwrap();
    assert!(
        unfenced(&promised.text).starts_with("\"later\"\n"),
        "{}",
        promised.text
    );
    let broken = tools.call("evaluate", json!({"js": "nope.nope"})).await;
    assert!(matches!(broken, Err(Error::Page(_))));
    let big = tools
        .call("evaluate", json!({"js": "'y'.repeat(40000)"}))
        .await
        .unwrap();
    assert!(big.text.len() < 16_500, "{} bytes", big.text.len());
    assert!(big.text.contains("output stored as out-1"));
    env.close().await;
}

/// `check` is idempotent, handles ARIA switches and refuses what it cannot do.
#[tokio::test(flavor = "multi_thread")]
async fn check_sets_state() {
    let (env, tools) = tools_at("controls.html").await;
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let agree = ref_in(&snap.text, "checkbox \"Agree to terms\"");
    let on = tools.call("check", json!({"ref": agree})).await.unwrap();
    assert!(
        on.text.contains(&format!("ok: checked {agree}")),
        "{}",
        on.text
    );
    assert!(on.text.contains("[checked=true]"), "{}", on.text);
    let again = tools
        .call(
            "check",
            json!({"ref": agree, "checked": true, "diff": "summary"}),
        )
        .await
        .unwrap();
    assert!(
        again.text.contains(&format!("{agree} already checked")),
        "{}",
        again.text
    );
    let off = tools
        .call("check", json!({"ref": agree, "checked": false}))
        .await
        .unwrap();
    assert!(
        off.text.contains(&format!("ok: unchecked {agree}")),
        "{}",
        off.text
    );
    let switch = ref_in(&snap.text, "switch \"Dark mode\"");
    let sw = tools.call("check", json!({"ref": switch})).await.unwrap();
    assert!(
        sw.text.contains(&format!("ok: checked {switch}")),
        "{}",
        sw.text
    );
    let large = ref_in(&snap.text, "radio \"Large\"");
    let radio = tools
        .call("check", json!({"ref": large, "checked": false}))
        .await;
    assert!(matches!(radio, Err(Error::Page(m)) if m.contains("radio")));
    let heading = ref_in(&snap.text, "heading \"Controls\"");
    let bad = tools.call("check", json!({"ref": heading})).await;
    assert!(matches!(bad, Err(Error::Page(m)) if m.contains("not a checkbox")));
    env.close().await;
}

/// `click` takes viewport coordinates as an alternative to a ref.
#[tokio::test(flavor = "multi_thread")]
async fn click_at_coordinates() {
    let (env, tools) = tools_at("controls.html").await;
    let r = tools
        .call("click", json!({"x": 350, "y": 220}))
        .await
        .unwrap();
    assert!(r.text.contains("ok: clicked at (350, 220)"), "{}", r.text);
    let text = tools
        .call("read", json!({"selector": "#ptout"}))
        .await
        .unwrap();
    assert!(
        unfenced(&text.text).starts_with("clicked at 350,220"),
        "{}",
        text.text
    );
    for bad in [json!({"x": 1}), json!({})] {
        assert!(matches!(
            tools.call("click", bad).await,
            Err(Error::InvalidArgument(_))
        ));
    }
    env.close().await;
}

/// `drag` works for mouse-event drags and for HTML5 drag and drop.
#[tokio::test(flavor = "multi_thread")]
async fn drag_between_elements() {
    let (env, tools) = tools_at("controls.html").await;
    let snap = tools
        .call("snapshot", json!({"interactive": false}))
        .await
        .unwrap();
    let handle = ref_in(&snap.text, "text \"Handle\"");
    let zone = ref_in(&snap.text, "text \"Zone\"");
    let r = tools
        .call("drag", json!({"from": handle, "to": zone}))
        .await
        .unwrap();
    assert!(
        r.text.contains(&format!("ok: dragged {handle} to {zone}")),
        "{}",
        r.text
    );
    let out = tools
        .call("read", json!({"selector": "#dragout"}))
        .await
        .unwrap();
    assert!(
        unfenced(&out.text).starts_with("mouse dropped"),
        "{}",
        out.text
    );
    let src = ref_in(&snap.text, "text \"Drag me\"");
    let dst = ref_in(&snap.text, "text \"Drop here\"");
    tools
        .call("drag", json!({"from": src, "to": dst, "diff": "none"}))
        .await
        .unwrap();
    let out = tools
        .call("read", json!({"selector": "#dragout"}))
        .await
        .unwrap();
    assert!(
        unfenced(&out.text).starts_with("html5 dropped payload"),
        "{}",
        out.text
    );
    env.close().await;
}

/// `upload` hands files to a file input and rejects missing files.
#[tokio::test(flavor = "multi_thread")]
async fn upload_files() {
    let (env, tools) = tools_at("controls.html").await;
    let dir = scratch_dir().join(format!("upload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, "12345").unwrap();
    std::fs::write(&b, "xy").unwrap();
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let input = ref_in(&snap.text, "Attachment");
    let r = tools
        .call(
            "upload",
            json!({"ref": input, "paths": [a.display().to_string(), b.display().to_string()]}),
        )
        .await
        .unwrap();
    assert!(
        r.text
            .contains(&format!("ok: uploaded 2 file(s) to {input}")),
        "{}",
        r.text
    );
    let info = tools
        .call("read", json!({"selector": "#fileinfo"}))
        .await
        .unwrap();
    assert!(
        unfenced(&info.text).starts_with("a.txt:5,b.txt:2"),
        "{}",
        info.text
    );
    let missing = tools
        .call(
            "upload",
            json!({"ref": input, "paths": ["/nonexistent/file"]}),
        )
        .await;
    assert!(matches!(missing, Err(Error::NotFound(_))));
    let empty = tools
        .call("upload", json!({"ref": input, "paths": []}))
        .await;
    assert!(matches!(empty, Err(Error::InvalidArgument(_))));
    let _ = std::fs::remove_dir_all(&dir);
    env.close().await;
}

/// `pdf` writes a PDF to the requested path and returns it.
#[tokio::test(flavor = "multi_thread")]
async fn pdf_is_saved() {
    let (env, tools) = tools_at("article.html").await;
    let dir = scratch_dir().join(format!("pdf-{}", std::process::id()));
    let path = dir.join("out/article.pdf");
    let r = tools
        .call("pdf", json!({"path": path.display().to_string()}))
        .await
        .unwrap();
    assert!(r.text.starts_with("ok: saved PDF to "), "{}", r.text);
    assert!(r.text.contains("article.pdf"), "{}", r.text);
    let bytes = std::fs::read(&path).unwrap();
    assert!(
        bytes.starts_with(b"%PDF"),
        "{:?}",
        &bytes[..8.min(bytes.len())]
    );
    let _ = std::fs::remove_dir_all(&dir);
    env.close().await;
}

/// The sandbox exposes grep, read, check, click at coordinates, upload, pdf,
/// drag and downloads.
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_has_the_new_methods() {
    let env = Env::new().await;
    let dir = scratch_dir().join(format!("sandbox-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s.txt");
    std::fs::write(&file, "abc").unwrap();
    let pdf = dir.join("s.pdf");
    let script = format!(
        r##"
        await page.navigate("{}");
        const hits = await page.grep("checkbox", {{ limit: 5 }});
        const agree = hits[0].match(/\[ref=(e\d+)\]/)[1];
        await page.check(agree);
        const again = await page.check(agree, true);
        const switchHits = await page.grep("^- switch", "snapshot");
        const text = await page.grep("^Drag me", {{ over: "text" }});
        const md = await page.read({{ format: "markdown", selector: "h1" }});
        const links = await page.read("links");
        await page.click({{ x: 350, y: 220 }});
        const point = await page.read({{ selector: "#ptout" }});
        const input = (await page.grep("Attachment"))[0].match(/\[ref=(e\d+)\]/)[1];
        await page.upload(input, ["{}"]);
        const info = await page.read({{ selector: "#fileinfo" }});
        const src = (await page.grep('text "Drag me"'))[0].match(/\[ref=(e\d+)\]/)[1];
        const dst = (await page.grep('text "Drop here"'))[0].match(/\[ref=(e\d+)\]/)[1];
        await page.drag(src, dst);
        const dropped = await page.read({{ selector: "#dragout" }});
        const saved = await page.pdf("{}");
        return {{ hits: hits.length, again: again.message, switchHits, text, md, links, point, info, dropped, saved, downloads: await page.downloads() }};
        "##,
        env.url("controls.html"),
        file.display(),
        pdf.display()
    );
    let out = run(&env.browser, &script, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{out:?}");
    let v = out.value.unwrap();
    assert_eq!(v["hits"], 1);
    assert!(
        v["again"].as_str().unwrap().contains("already checked"),
        "{v}"
    );
    assert_eq!(v["switchHits"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["text"], json!(["Drag me"]));
    assert_eq!(v["md"], "# Controls");
    assert_eq!(v["links"], "");
    assert_eq!(v["point"], "clicked at 350,220");
    assert_eq!(v["info"], "s.txt:3");
    assert_eq!(v["dropped"], "html5 dropped payload");
    assert_eq!(v["saved"], pdf.display().to_string());
    assert_eq!(v["downloads"], json!([]));
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
    let _ = std::fs::remove_dir_all(&dir);
    env.close().await;
}
