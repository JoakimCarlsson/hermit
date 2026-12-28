(() => {
  const g = globalThis;
  const call = g.__call;
  const emit = g.__log;
  const mark = g.__mark;
  const addCheck = g.__check;
  const nap = g.__sleep;
  const baseTab = g.__tab === undefined ? null : g.__tab;
  const human = g.__human === true;
  const width = Number(g.__limit) || 4;
  for (const key of ['__call', '__log', '__mark', '__check', '__sleep', '__tab', '__human', '__limit']) delete g[key];
  const sleep = (ms) => nap(Math.max(0, Number(ms) || 0));
  const timers = new Set();
  let nextTimer = 0;
  let parallelDepth = 0;
  g.sleep = sleep;
  g.setTimeout = (fn, ms, ...args) => {
    const id = ++nextTimer;
    timers.add(id);
    sleep(ms).then(() => { if (timers.delete(id)) fn(...args); });
    return id;
  };
  g.clearTimeout = (id) => { timers.delete(id); };
  const invoke = async (name, args) => {
    const r = JSON.parse(await call(name, JSON.stringify(args === undefined ? null : args, (k, v) => v instanceof RegExp ? { $regexp: String(v) } : v)));
    if (r.error !== undefined) throw new Error(r.error);
    return r.ok;
  };
  const rx = (p) => p instanceof RegExp ? `(?${p.flags.includes('s') ? 's' : ''}${p.flags.includes('m') ? 'm' : ''}${p.flags.includes('i') ? 'i' : '-i'})${p.source}` : p;
  const opts = (v, key) => (v !== null && typeof v === 'object' && !Array.isArray(v) && !(v instanceof RegExp)) ? v : (v === undefined ? {} : { [key]: v });
  const plain = (value) => {
    if (value === undefined) return null;
    try {
      const text = JSON.stringify(value);
      return text === undefined ? null : JSON.parse(text);
    } catch (_) {
      return String(value);
    }
  };
  const aim = (t) => {
    if (typeof t === 'number') return { ref: String(t) };
    if (typeof t === 'string') return /^(e|ref=)?\d+$/i.test(t) ? { ref: t } : { selector: t };
    if (t !== null && typeof t === 'object' && !(t instanceof RegExp)) return t;
    return t === undefined || t === null ? {} : { ref: t };
  };
  const timeoutOf = (o) => (o && Number.isFinite(o.timeout)) ? { timeout: o.timeout } : {};
  const lastStatus = (line) => { const m = /->\s*(\S+)/.exec(line); return m ? m[1] : ''; };
  const handle = (tab, owner) => {
    const state = { closed: false };
    const inv = async (name, args) => {
      if (state.closed) throw new Error(`${name}: the page is closed`);
      return invoke(name, args);
    };
    const evaluate = (code, arg) => inv('evaluate', { tab, js: typeof code === 'function' ? `(${code.toString()})(${JSON.stringify(arg === undefined ? null : arg)})` : code });
    const requests = (pattern) => { mark(); return inv('requests', { tab, pattern: pattern === undefined ? '' : String(pattern) }); };
    const h = {
      navigate: (url) => inv('navigate', { tab, url }),
      goto: async (url) => {
        mark();
        const r = await inv('navigate', { tab, url: url === undefined ? undefined : String(url), raw: true });
        return typeof r === 'string' ? r : r.message;
      },
      click: (t, o) => {
        const a = Object.assign({ tab }, aim(t));
        if (o && o.human !== undefined ? o.human === true : human) a.human = true;
        return inv('click', a);
      },
      hover: (t) => inv('hover', Object.assign({ tab }, aim(t))),
      type: (t, text, o) => inv('type', Object.assign({ tab }, aim(t), { text },
        o && Number.isFinite(o.delay) ? { delay_ms: Math.max(Number(o.delay), 1) } : {},
        o && o.submit === true ? { submit: true } : {})),
      fill: (t, text) => inv('fill', Object.assign({ tab }, aim(t), { text })),
      select: (t, value) => inv('select_option', Object.assign({ tab }, aim(t), { value })),
      press: (key, o) => inv('press', Object.assign({ tab, key }, Array.isArray(o) ? { modifiers: o } : (o || {}))),
      scroll: (o) => inv('scroll', Object.assign({ tab }, opts(o, 'direction'))),
      waitFor: (o, extra) => inv('wait_for', Object.assign({ tab }, opts(o, 'text'), timeoutOf(extra))),
      waitForPopup: async (o) => {
        const { id } = await inv('wait_popup', Object.assign({ tab }, timeoutOf(o)));
        return Object.assign(handle(id, null), { id, close: () => invoke('close', { id }) });
      },
      snapshot: (o) => inv('snapshot', Object.assign({ tab }, o || {})),
      find: (o) => inv('find', Object.assign({ tab }, o || {})),
      url: () => inv('url', { tab }),
      text: (selector) => selector === undefined
        ? inv('text', { tab })
        : evaluate(`(() => { const el = document.querySelector(${JSON.stringify(String(selector))}); return el ? el.innerText : null; })()`),
      evaluate,
      title: () => { mark(); return inv('evaluate', { tab, js: 'document.title' }); },
      check: (t, checked) => inv('check', Object.assign({ tab }, aim(t), { checked: checked === undefined ? true : checked })),
      drag: (from, to) => inv('drag', { tab, from, to }),
      upload: (t, paths) => inv('upload', Object.assign({ tab }, aim(t), { paths: Array.isArray(paths) ? paths : [paths] })),
      pdf: (path) => inv('pdf', { tab, path }),
      grep: (pattern, o) => inv('grep', Object.assign({ tab, pattern: rx(pattern) }, typeof o === 'string' ? { over: o } : (o || {}))),
      read: (o) => inv('read', Object.assign({ tab }, typeof o === 'string' ? { format: o } : (o || {}))),
      downloads: () => inv('downloads', { tab }),
      screenshot: (o) => {
        mark();
        return inv('screenshot', { tab, full_page: !!(o && o.fullPage), selector: o ? o.selector : undefined });
      },
      waitForResponse: (pattern, o) => {
        mark();
        const timeout = o && Number.isFinite(o.timeout) ? Number(o.timeout) : 10000;
        return inv('wait_response', { tab, pattern: String(pattern), timeout, type: o && typeof o.type === 'string' ? o.type : undefined });
      },
      requests,
      count: async (pattern) => {
        const found = await requests(pattern);
        const statuses = {};
        let failed = 0;
        for (const line of found) {
          const status = lastStatus(line);
          statuses[status] = (statuses[status] || 0) + 1;
          if (!/^\d+$/.test(status)) failed += 1;
        }
        return { total: found.length, statuses, failed };
      },
      close: async () => {
        if (state.closed || owner === null) return;
        state.closed = true;
        await invoke('close_page', { context: owner, page: tab });
      },
    };
    h.wait_for = h.waitFor;
    h.wait = sleep;
    return h;
  };
  const newContext = (options) => {
    mark();
    const given = options && typeof options === 'object' ? options : {};
    const ready = invoke('context', { options: given }).then((r) => r.id);
    ready.catch(() => { });
    let closed = false;
    const methods = {
      newPage: async () => {
        const id = await ready;
        if (closed) throw new Error('newPage: the context is closed');
        for (; ;) {
          try {
            const r = await invoke('new_page', { context: id, tab: baseTab });
            return handle(r.page, id);
          } catch (e) {
            if (parallelDepth > 0 && String(e.message).includes('which is the limit')) {
              await sleep(50);
              continue;
            }
            throw e;
          }
        }
      },
      close: async () => {
        const id = await ready;
        if (closed) return;
        closed = true;
        await invoke('close_context', { context: id });
      },
    };
    const promise = ready.then(() => methods);
    return Object.assign(promise, methods);
  };
  const parallel = async (items, work, limit) => {
    mark();
    const list = Array.from(items);
    const results = new Array(list.length);
    const lanes = Math.max(1, Math.min(list.length || 1, Number.isFinite(limit) ? Math.floor(limit) : width));
    let next = 0;
    parallelDepth += 1;
    try {
      await Promise.all(Array.from({ length: lanes }, async () => {
        for (; ;) {
          const index = next++;
          if (index >= list.length) return;
          try {
            results[index] = { ok: true, value: plain(await work(list[index], index)) };
          } catch (error) {
            results[index] = { ok: false, error: error instanceof Error ? error.message : String(error) };
          }
        }
      }));
    } finally {
      parallelDepth -= 1;
    }
    return results;
  };
  g.page = handle(baseTab, null);
  g.browser = {
    tabs: (all) => invoke('tabs', { all: all === true }),
    adopt: (id) => invoke('adopt', { id }),
    open: (url) => invoke('open', { url }),
    close: (id) => invoke('close', { id }),
    select: (id) => invoke('select', { id }),
    page: (id) => handle(id, null),
    newContext,
  };
  g.parallel = parallel;
  g.check = (name, ok, detail) => {
    mark();
    const text = detail === undefined ? '' : typeof detail === 'string' ? detail : JSON.stringify(plain(detail));
    addCheck(String(name), Boolean(ok), text);
    return Boolean(ok);
  };
  const fmt = (a) => a.map((x) => typeof x === 'string' ? x : JSON.stringify(plain(x))).join(' ');
  g.log = (...a) => emit(fmt(a));
  g.console = { log: g.log, info: g.log, warn: g.log, error: g.log };
})();
