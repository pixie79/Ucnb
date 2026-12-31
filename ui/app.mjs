import {
  AGGS, MARKS, autoChart, buildRequest, chartSpec, cleanChart, columnStats, completionAt,
  fqName, fromArrow, isNumericType, jobRows, keptOutput, markdownBlocks, quoteIdent, rankCompletions,
  sameTable, tablesIn,
} from '/assets/lib.mjs';

const DRAG = 'application/x-ucnb';
const MAX_GRID_ROWS = 500;
const RUN = '▶ Run';
const STOP = '■ Stop';
const OPS = [
  ['eq', 'is'], ['ne', 'is not'], ['gt', '>'], ['ge', '≥'], ['lt', '<'], ['le', '≤'],
  ['contains', 'contains'], ['is_null', 'is empty'], ['not_null', 'is not empty'],
];
const BUILD_AGGS = [
  ['sum', 'Sum'], ['avg', 'Average'], ['min', 'Min'], ['max', 'Max'],
  ['count', 'Count'], ['count_distinct', 'Count distinct'],
];

// ---- session --------------------------------------------------------------
// The token arrives in the URL fragment, which browsers never send to a server.
let session = new URLSearchParams(location.hash.slice(1)).get('token');
try {
  if (session) sessionStorage.setItem('ucnb', session);
  else session = sessionStorage.getItem('ucnb');
} catch { /* storage blocked: the token still works until reload */ }
if (location.hash) history.replaceState(null, '', location.pathname);

async function request(method, path, body) {
  const headers = { Authorization: `Bearer ${session}` };
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const res = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  if (res.ok) return res;
  if (res.status === 401) throw new Error('This tab has no session token. Open the link ucnb printed in the terminal.');
  const data = await res.json().catch(() => null);
  throw new Error(data?.error || `${res.status} ${res.statusText}`);
}
const api = async (method, path, body) => (await request(method, path, body)).json();

/** Run SQL; rows arrive as an Arrow stream, so types are exact. */
async function query(body, path = '/api/query') {
  const res = await request('POST', path, body);
  const table = Arrow.tableFromIPC(new Uint8Array(await res.arrayBuffer()));
  return {
    ...fromArrow(table, Arrow),
    truncated: res.headers.get('x-ucnb-truncated') === '1',
    elapsed_ms: Number(res.headers.get('x-ucnb-elapsed-ms')),
  };
}

// ---- tiny DOM helpers -----------------------------------------------------
// Everything goes through textContent/properties: no HTML strings, ever.
function h(tag, props = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k in el) el[k] = v;
    else el.setAttribute(k, v);
  }
  return put(el, ...kids);
}
/** Append children, skipping the null/false left by `cond && element`. */
const put = (el, ...kids) => { el.append(...kids.flat().filter((k) => k !== null && k !== undefined && k !== false)); return el; };
const $ = (id) => document.getElementById(id);
const select = (options, value, onchange, label) =>
  h('select', { 'aria-label': label, onchange: (e) => onchange(e.target.value) },
    options.map(([v, text]) => h('option', { value: v, selected: v === value }, text ?? v)));

let toastTimer;
function toast(msg, bad = false) {
  const t = $('toast');
  t.textContent = msg;
  t.className = bad ? 'bad' : '';
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.textContent = ''; }, bad ? 8000 : 3000);
}
const fail = (e) => toast(e.message || String(e), true);

function dialog(title, fill) {
  const body = $('dlg-body');
  const close = () => $('dlg').close();
  body.replaceChildren(h('h3', {}, title));
  fill(body, close);
  put(body, h('div', { class: 'row' }, h('button', { type: 'button', onclick: close }, 'Close')));
  $('dlg').showModal();
}

// ---- state ----------------------------------------------------------------
// pySession names this notebook's Python process; a page load is a new one.
const state = { status: null, raw: null, cells: [], active: null, dirty: false, pySession: crypto.randomUUID() };
let nextId = 1;
const colCache = new Map();

const newCell = (kind, mode) => ({
  id: nextId++, kind, source: '', ucnb: mode ? { mode } : {}, raw: null,
  result: null, error: null, running: false, view: null,
});
const modeOf = (cell) => cell.ucnb.mode || 'sql';
const markDirty = () => { state.dirty = true; };
/** What a cell would run as it stands: a result is the cell's own only while this is unchanged. */
const stamp = (cell) => JSON.stringify([cell.source, modeOf(cell) === 'build' ? cell.ucnb.build : null]);

/** What is under a catalog, schema or table (or the catalogs, for `{}`), remembered. */
function treeOf(ref) {
  const key = String(new URLSearchParams(ref));
  if (!colCache.has(key)) {
    colCache.set(key, api('GET', `/api/tree?${key}`).catch((e) => { colCache.delete(key); throw e; }));
  }
  return colCache.get(key);
}
const columnsOf = ({ catalog, schema, table }) => treeOf({ catalog, schema, table });

// ---- notebook <-> server --------------------------------------------------
const toDto = () => {
  const keep = $('keep-out').checked;
  return {
    raw: state.raw,
    keep_outputs: keep,
    // A result goes into the file only if it is the result of the cell as it now reads.
    cells: state.cells.map((c) => ({
      kind: c.kind, source: c.source, ucnb: c.ucnb, raw: c.raw,
      output: keep && c.ran === stamp(c) ? keptOutput(c.result, c.printed) : undefined,
    })),
  };
};

function loadNotebook(dto, name) {
  resetPython();
  state.raw = dto.raw ?? null;
  state.cells = dto.cells.map((c) => {
    const cell = { ...newCell(c.kind), source: c.source, ucnb: c.ucnb || {}, raw: c.raw ?? null };
    if (c.output) {
      // The server has already reduced a file's result to plain values in a fixed shape.
      cell.result = c.output.columns ? { ...c.output, kept: true } : null;
      cell.printed = c.output.text || '';
      cell.ran = stamp(cell);
    }
    return cell;
  });
  $('keep-out').checked = !!dto.keep_outputs;
  state.active = null;
  state.dirty = false;
  if (name) $('nb-name').value = name;
  renderAll();
}

function notebookName() {
  let name = $('nb-name').value.trim() || 'untitled';
  if (!name.endsWith('.ipynb')) name += '.ipynb';
  $('nb-name').value = name;
  return name;
}

// ---- cells ----------------------------------------------------------------
function renderAll() {
  $('cells').replaceChildren(...state.cells.map(renderCell));
}

function setActive(cell) {
  if (state.active === cell) return;
  state.active?.el?.classList.remove('active');
  state.active = cell;
  cell.el.classList.add('active');
}

/** Rebuild a cell's controls. Not called while typing, so focus is kept. */
function rerender(cell) {
  const old = cell.el;
  old.replaceWith(renderCell(cell));
}

function move(cell, by) {
  const i = state.cells.indexOf(cell);
  const j = i + by;
  if (j < 0 || j >= state.cells.length) return;
  state.cells.splice(i, 1);
  state.cells.splice(j, 0, cell);
  markDirty();
  renderAll();
}

function remove(cell) {
  state.cells = state.cells.filter((c) => c !== cell);
  if (state.active === cell) state.active = null;
  markDirty();
  renderAll();
}

function setMode(cell, mode) {
  cell.ucnb.mode = mode;
  cell.error = null;
  markDirty();
  rerender(cell);
}

function renderCell(cell) {
  const mode = modeOf(cell);
  const pythonOn = cell.kind === 'python' && state.status?.python;
  const label = { sql: 'Query', markdown: 'Text', python: pythonOn ? 'Python' : 'Python (switched off in the config, not run here)', other: 'Code kept from another tool (not run here)' }[cell.kind];
  const bar = h('div', { class: 'bar' }, h('b', {}, label));
  if (cell.kind === 'sql') {
    put(bar, 
      h('span', { class: 'tabs', role: 'group', 'aria-label': 'How to write this query' },
        [['build', 'Build'], ['ask', 'Ask'], ...(state.status?.genie?.length || mode === 'genie' ? [['genie', 'Genie']] : []), ['sql', 'SQL']].map(([m, text]) =>
          h('button', { 'aria-pressed': String(mode === m), onclick: () => setMode(cell, m) }, text))),
      (cell.runBtn = h('button', { class: 'primary', onclick: () => run(cell) }, cell.running ? STOP : RUN)),
    );
  }
  if (pythonOn) put(bar, (cell.runBtn = h('button', { class: 'primary', onclick: () => run(cell) }, cell.running ? STOP : RUN)));
  put(bar, 
    h('span', { class: 'grow' }),
    h('button', { class: 'small', 'aria-label': 'Move cell up', onclick: () => move(cell, -1) }, '↑'),
    h('button', { class: 'small', 'aria-label': 'Move cell down', onclick: () => move(cell, 1) }, '↓'),
    h('button', { class: 'small', 'aria-label': 'Delete cell', onclick: () => remove(cell) }, '✕'),
  );

  const body = h('div', { class: 'body' });
  cell.cm = null;
  if (cell.kind === 'markdown' && cell.source.trim() && !cell.editing) {
    const edit = () => { cell.editing = true; rerender(cell); cell.el.querySelector('textarea').focus(); };
    put(bar, h('button', { class: 'small', onclick: edit }, 'Edit'));
    put(body, h('div', { class: 'md', ondblclick: edit }, markdownView(cell.source)));
  } else if (cell.kind === 'markdown') {
    const done = () => { cell.editing = false; rerender(cell); };
    put(bar, h('button', { class: 'small', onclick: done }, 'Done'));
    put(body, h('textarea', {
      value: cell.source, 'aria-label': 'Text (Markdown; Ctrl or Cmd + Enter shows it)', placeholder: 'Notes… Markdown works: # heading, **bold**, - list',
      oninput: (e) => { cell.source = e.target.value; markDirty(); },
      onkeydown: (e) => { if (e.key === 'Escape' || (e.key === 'Enter' && (e.ctrlKey || e.metaKey))) { e.preventDefault(); done(); } },
    }));
  } else if (cell.kind === 'other' || (cell.kind === 'python' && !pythonOn)) {
    body.classList.add('other');
    put(body, h('pre', {}, cell.source));
  } else if (cell.kind === 'python') {
    editor(cell, body, null, 'Python');
  } else if (mode === 'build') {
    buildBody(cell, body);
  } else if (mode === 'ask') {
    askBody(cell, body);
  } else if (mode === 'genie') {
    genieBody(cell, body);
  } else {
    editor(cell, body);
  }
  cell.outEl = h('div');
  put(body, cell.outEl);

  const el = h('article', { class: `cell${state.active === cell ? ' active' : ''}` }, bar, body);
  cell.el = el;
  el.addEventListener('focusin', () => setActive(cell));
  el.addEventListener('click', () => setActive(cell));
  el.addEventListener('dragover', (e) => {
    if (!e.dataTransfer.types.includes(DRAG)) return;
    e.preventDefault();
    el.classList.add('over');
  });
  el.addEventListener('dragleave', () => el.classList.remove('over'));
  el.addEventListener('drop', (e) => {
    el.classList.remove('over');
    // The SQL editor inserts dropped text itself, at the drop position.
    if (e.target.closest?.('.CodeMirror')) return;
    e.preventDefault();
    try { addToCell(cell, JSON.parse(e.dataTransfer.getData(DRAG))); } catch (err) { fail(err); }
  });
  renderOutput(cell);
  return el;
}

/** Markdown as page elements. Built with DOM calls only: a file's text is never markup. */
function markdownView(text) {
  const spans = (list) => list.map((s) => ({
    text: () => s.text,
    b: () => h('strong', {}, s.text),
    i: () => h('em', {}, s.text),
    code: () => h('code', {}, s.text),
    link: () => h('a', { href: s.href, target: '_blank', rel: 'noopener noreferrer' }, s.text),
  })[s.t]());
  return markdownBlocks(text).map((b) => ({
    h: () => h(`h${Math.min(b.level + 1, 6)}`, {}, spans(b.spans)),
    p: () => h('p', {}, spans(b.spans)),
    quote: () => h('blockquote', {}, spans(b.spans)),
    code: () => h('pre', {}, b.text),
    hr: () => h('hr'),
    ul: () => h('ul', {}, b.items.map((item) => h('li', {}, spans(item)))),
    ol: () => h('ol', {}, b.items.map((item) => h('li', {}, spans(item)))),
  })[b.type]());
}

// ---- autocomplete ---------------------------------------------------------
const SQL_WORDS = Object.keys(CodeMirror.resolveMode('text/x-sql').keywords || {});

/** Names that fit at the cursor: what follows a dot, or columns, catalogs and SQL words. */
async function sqlHint(cm, explicit) {
  const cur = cm.getCursor();
  // Nothing to suggest inside a comment or a 'text' value; a "quoted name" is a name.
  const token = cm.getTokenAt(cur);
  if (/comment/.test(token.type) || (/string/.test(token.type) && !token.string.startsWith('"'))) return null;
  const at = completionAt(cm.getRange({ line: cur.line, ch: 0 }, cur));
  if (!at) return null;
  // Typing one letter should not open a list of every keyword.
  if (!explicit && !at.path.length && at.prefix.length < 2) return null;
  // Always quoted: no list of words is complete enough to say when a bare name is safe.
  const named = (rows, kind) => rows.map(([name, type]) => ({ label: name, text: quoteIdent(name), kind: kind || type }));
  const quiet = (promise) => promise.catch(() => []);
  const tables = tablesIn(cm.getValue());
  let found = [];
  if (at.path.length === 1) {
    // An alias or table name from this query, else a catalog.
    const table = tables.find((t) => t.alias.toLowerCase() === at.path[0].toLowerCase());
    found = table ? named(await quiet(columnsOf(table))) : named(await quiet(treeOf({ catalog: at.path[0] })), 'schema');
  } else if (at.path.length === 2) {
    found = named(await quiet(treeOf({ catalog: at.path[0], schema: at.path[1] })), 'table');
  } else if (at.path.length === 3) {
    found = named(await quiet(columnsOf({ catalog: at.path[0], schema: at.path[1], table: at.path[2] })));
  } else if (!at.path.length) {
    const columns = await Promise.all(tables.map((t) => quiet(columnsOf(t))));
    found = [
      ...columns.flatMap((c) => named(c)),
      ...named(await quiet(treeOf({})), 'catalog'),
      ...(state.status?.functions || []).map(([name]) => ({ label: name, text: `${name}(`, kind: 'function' })),
      ...SQL_WORDS.map((w) => ({ label: w.toUpperCase(), text: w.toUpperCase(), kind: '' })),
    ];
  }
  const list = rankCompletions(found, at.prefix).map((c) => ({ text: c.text, displayText: c.kind ? `${c.label}  ${c.kind}` : c.label }));
  // The cursor may have moved while the names were fetched.
  const now = cm.getCursor();
  if (!list.length || now.line !== cur.line || now.ch !== cur.ch) return null;
  return { list, from: { line: cur.line, ch: at.from }, to: cur };
}

function editor(cell, host, mode = 'text/x-sql', language = 'SQL') {
  const runIt = () => { cm.state.completionActive?.close(); if (!cell.running) run(cell); };
  const sql = mode === 'text/x-sql';
  const hint = (explicit) => cm.showHint({ hint: (c) => sqlHint(c, explicit), completeSingle: false });
  const cm = CodeMirror(host, {
    value: cell.source, mode, indentUnit: 4, lineNumbers: true, lineWrapping: true, viewportMargin: Infinity,
    extraKeys: { 'Ctrl-Enter': runIt, 'Cmd-Enter': runIt, ...(sql && { 'Ctrl-Space': () => hint(true) }) },
  });
  cm.getInputField().setAttribute('aria-label', `${language} (Ctrl or Cmd + Enter runs${sql ? '; Ctrl + Space suggests names' : ''})`);
  cm.on('change', () => { cell.source = cm.getValue(); markDirty(); });
  if (sql) cm.on('inputRead', (_, change) => { if (/^[\w."]$/.test(change.text[0])) hint(false); });
  cell.cm = cm;
  requestAnimationFrame(() => cm.refresh());
}

// ---- Build mode -----------------------------------------------------------
const buildOf = (cell) =>
  (cell.ucnb.build ??= { table: null, dimensions: [], measures: [], filters: [], limit: 1000 });

function chip(label, onremove, ...controls) {
  return h('span', { class: 'chip' }, label, controls,
    h('button', { class: 'small', 'aria-label': `Remove ${label}`, onclick: onremove }, '✕'));
}

function buildBody(cell, body) {
  const b = buildOf(cell);
  const change = (fn) => { fn(); markDirty(); rerender(cell); };

  put(body, h('div', { class: 'zone' }, h('b', {}, 'Table'),
    b.table
      ? chip(fqName(b.table), () => change(() => { cell.ucnb.build = undefined; buildOf(cell); }))
      : h('span', { class: 'hint' }, 'Drag a table here from the Data panel, or press + next to a table.')));
  if (!b.table) return;

  const fields = h('div', { class: 'fields' }, h('span', { class: 'hint' }, 'Loading columns…'));
  put(body, fields);
  columnsOf(b.table).then((cols) => {
    fields.replaceChildren(...cols.map(([name, type]) => h('div', {},
      h('span', { title: `${name} (${type})` }, name),
      h('button', { class: 'small', 'aria-label': `Group by ${name}`, onclick: () => change(() => { if (!b.dimensions.includes(name)) b.dimensions.push(name); }) }, 'Group'),
      h('button', { class: 'small', 'aria-label': `Measure ${name}`, onclick: () => change(() => b.measures.push({ agg: isNumericType(type) ? 'sum' : 'count', column: name })) }, 'Measure'),
      h('button', { class: 'small', 'aria-label': `Filter on ${name}`, onclick: () => change(() => b.filters.push({ column: name, op: 'eq', value: '' })) }, 'Filter'),
    )));
  }).catch((e) => fields.replaceChildren(h('span', { class: 'error' }, e.message)));

  put(body, 
    h('div', { class: 'zone' }, h('b', {}, 'Group by'),
      b.dimensions.map((d) => chip(d, () => change(() => { b.dimensions = b.dimensions.filter((x) => x !== d); })))),
    h('div', { class: 'zone' }, h('b', {}, 'Measures'),
      b.measures.map((m, i) => chip(m.column ?? 'rows', () => change(() => b.measures.splice(i, 1)),
        m.column && select(BUILD_AGGS, m.agg, (v) => { m.agg = v; markDirty(); }, `Summary for ${m.column}`))),
      h('button', { class: 'small', onclick: () => change(() => b.measures.push({ agg: 'count' })) }, '+ Count rows')),
    h('div', { class: 'zone' }, h('b', {}, 'Filters'),
      b.filters.map((f, i) => {
        const value = h('input', {
          value: f.value ?? '', 'aria-label': `Value for ${f.column}`, placeholder: 'value',
          hidden: f.op === 'is_null' || f.op === 'not_null',
          oninput: (e) => { f.value = e.target.value; markDirty(); },
        });
        return chip(f.column, () => change(() => b.filters.splice(i, 1)),
          select(OPS, f.op, (v) => { f.op = v; value.hidden = v === 'is_null' || v === 'not_null'; markDirty(); }, `Condition for ${f.column}`),
          value);
      })),
    h('label', {}, 'Show up to ', h('input', {
      type: 'number', min: 1, max: 100000, value: b.limit ?? 1000, style: 'width:90px',
      oninput: (e) => { b.limit = Number.parseInt(e.target.value, 10) || undefined; markDirty(); },
    }), ' rows'),
  );
}

async function buildSql(cell) {
  const b = buildOf(cell);
  if (!b.table) throw new Error('Add a table first.');
  const cols = await columnsOf(b.table);
  const numeric = new Set(cols.filter(([, type]) => isNumericType(type)).map(([name]) => name));
  return (await api('POST', '/api/build', buildRequest(b, (c) => numeric.has(c)))).sql;
}

// ---- Ask mode -------------------------------------------------------------
function askBody(cell, body) {
  const tables = (cell.ucnb.tables ??= []);
  const canAsk = !!state.status?.ai;
  const write = h('button', { disabled: !canAsk, onclick: async () => {
    write.disabled = true;
    write.textContent = 'Writing…';
    try {
      const { sql, problem, fixes } = await api('POST', '/api/ask', { prompt: cell.ucnb.prompt || '', tables });
      cell.source = sql;
      cell.error = problem ? `DuckDB does not accept this SQL yet. Edit it below, or ask again in other words.\n${problem}` : null;
      cell.askNote = fixes ? `The model corrected its SQL ${fixes === 1 ? 'once' : `${fixes} times`} after DuckDB objected. ` : '';
      markDirty();
    } catch (e) { cell.error = e.message; }
    rerender(cell);
  } }, 'Write SQL');

  put(body, 
    h('div', { class: 'zone' }, h('b', {}, 'Tables to ask about'),
      tables.map((t, i) => chip(fqName(t), () => { tables.splice(i, 1); markDirty(); rerender(cell); })),
      !tables.length && h('span', { class: 'hint' }, 'Drag one or more tables here.')),
    h('textarea', {
      value: cell.ucnb.prompt || '', 'aria-label': 'Your question',
      placeholder: 'Ask a question, e.g. "total stake by sport for last week"',
      oninput: (e) => { cell.ucnb.prompt = e.target.value; markDirty(); },
    }),
    h('div', { class: 'meta' }, write,
      canAsk
        ? 'Only table and column names are sent to the model, never your data.'
        : 'Ask needs a workspace connection and an [ai] endpoint in the config file.'),
  );
  if (cell.source) {
    put(body, h('div', { class: 'meta' }, `${cell.askNote || ''}DuckDB has planned the SQL below against your tables without running it. Read it, then press Run. It can only read data.`));
    editor(cell, body);
  }
}

// ---- Genie mode -----------------------------------------------------------
function genieBody(cell, body) {
  const spaces = state.status?.genie || [];
  const g = (cell.ucnb.genie ??= {
    space: spaces[0] || '', question: '',
    table: `genie_${crypto.randomUUID().replaceAll('-', '').slice(0, 12)}`,
  });
  if (!spaces.includes(g.space)) g.space = spaces[0] || g.space;
  if (!spaces.length) {
    put(body, h('p', { class: 'hint' }, 'Genie needs a [genie.<name>] block in the config file.'));
    return;
  }
  // One Genie request per cell at a time: a slow refresh must not land on top of a newer answer.
  const ask = h('button', { class: 'primary', onclick: async () => {
    if (cell.genieBusy) return;
    cell.genieBusy = true;
    ask.disabled = true;
    ask.textContent = 'Asking Genie… (this part runs on Databricks)';
    try {
      const a = await api('POST', '/api/genie/ask', { space: g.space, question: g.question, table: g.table, conversation_id: g.conversation_id });
      cell.genieBusy = false;
      g.conversation_id = a.conversation_id;
      g.message_id = a.attachment_id ? a.message_id : undefined;
      g.attachment_id = a.attachment_id || undefined;
      g.fetched_at = a.table ? new Date().toISOString() : undefined;
      g.note = [a.text, a.description, a.truncated && RESULT_FLAGS[0], a.typed === false && RESULT_FLAGS[2]]
        .filter(Boolean).join(' ').slice(0, 3900) || undefined;
      cell.source = a.sql || '';
      cell.error = null;
      cell.result = null;
      markDirty();
      rerender(cell);
      if (a.table) run(cell);
    } catch (e) {
      cell.genieBusy = false;
      cell.error = e.message;
      rerender(cell);
    }
  } }, g.fetched_at ? 'Ask again' : 'Ask Genie');

  // Same SQL, fresh rows: runs on Databricks again without re-asking Genie.
  const refresh = g.attachment_id && h('button', { onclick: async () => {
    if (cell.genieBusy) return;
    cell.genieBusy = true;
    refresh.disabled = true;
    refresh.textContent = 'Refreshing… (runs on Databricks)';
    try {
      const r = await api('POST', '/api/genie/refresh', {
        space: g.space, table: g.table, conversation_id: g.conversation_id,
        message_id: g.message_id, attachment_id: g.attachment_id,
      });
      cell.genieBusy = false;
      g.fetched_at = new Date().toISOString();
      // Kept in the note: running the cell clears `cell.error`.
      // The flags describe the rows now held, so they are rebuilt from this refresh.
      const note = RESULT_FLAGS.reduce((text, flag) => text.replace(flag, ''), g.note || '').trim();
      g.note = [note, r.truncated && RESULT_FLAGS[1], r.typed === false && RESULT_FLAGS[2]].filter(Boolean).join(' ') || undefined;
      cell.error = null;
      markDirty();
      rerender(cell);
      run(cell);
    } catch (e) {
      cell.genieBusy = false;
      cell.error = e.message;
      rerender(cell);
    }
  } }, 'Refresh data');
  if (cell.genieBusy) for (const b of [ask, refresh]) if (b) b.disabled = true;

  put(body, 
    spaces.length > 1 && h('label', {}, 'Space ', select(spaces.map((x) => [x]), g.space, (v) => {
      // Not while a request is out: its answer belongs to the space it was sent to.
      if (!cell.genieBusy) { g.space = v; g.conversation_id = g.message_id = g.attachment_id = undefined; markDirty(); }
      rerender(cell);
    }, 'Genie space')),
    h('textarea', {
      value: g.question, 'aria-label': 'Your question for Genie',
      placeholder: g.conversation_id ? 'Ask a follow-up, e.g. "now split that by month"' : 'Ask Genie a question about your data',
      oninput: (e) => { g.question = e.target.value; markDirty(); },
    }),
    h('div', { class: 'meta' }, ask, refresh,
      g.conversation_id && h('button', { onclick: () => { if (cell.genieBusy) return; g.conversation_id = g.message_id = g.attachment_id = undefined; markDirty(); rerender(cell); } }, 'Start a new conversation'),
      'Asking and refreshing each run once on Databricks. After that the answer is on this computer and free to explore.'),
    g.note && h('p', {}, g.note),
    g.fetched_at && h('div', { class: 'meta' },
      `As of ${new Date(g.fetched_at).toLocaleString()}. A snapshot, kept in memory until ucnb closes.`));
}

function genieSql(cell) {
  const g = cell.ucnb.genie;
  if (!g?.fetched_at) throw new Error('Ask Genie first.');
  return `SELECT * FROM memory.main.${quoteIdent(g.table)}`;
}

// ---- adding things from the Data panel -----------------------------------
function addToCell(cell, item) {
  if (!cell || cell.kind !== 'sql') throw new Error('Select a query cell first.');
  const table = { catalog: item.catalog, schema: item.schema, table: item.table };
  const mode = modeOf(cell);
  if (mode === 'sql') {
    cell.cm.replaceSelection(item.column ? quoteIdent(item.column) : fqName(table));
    cell.cm.focus();
    return;
  }
  if (mode === 'ask') {
    const tables = (cell.ucnb.tables ??= []);
    if (!tables.some((t) => sameTable(t, table))) tables.push(table);
  } else {
    let b = buildOf(cell);
    if (!sameTable(b.table, table)) {
      if (b.table && item.column) throw new Error('That column is from another table. A Build cell uses one table.');
      cell.ucnb.build = undefined;
      b = buildOf(cell);
      b.table = table;
    }
    if (item.column) {
      if (isNumericType(item.type || '')) b.measures.push({ agg: 'sum', column: item.column });
      else if (!b.dimensions.includes(item.column)) b.dimensions.push(item.column);
    }
  }
  markDirty();
  rerender(cell);
}

// ---- running and results --------------------------------------------------
/** Python runs on this computer as the user, so a person must say yes once per notebook. */
function allowPython() {
  state.pythonOk ||= window.confirm(
    'Run Python from this notebook on your computer?\n\n'
    + 'Python cells are not sandboxed: the code can read your files and use the network. '
    + 'Only continue if you trust where this notebook came from.');
  return state.pythonOk;
}

/**
 * A new notebook starts with no consent and its own Python session. The
 * server never reuses a process across sessions, so nothing carries over
 * even after a page reload; the stop here only frees the old one sooner.
 */
function resetPython() {
  api('POST', '/api/py/stop', { session: state.pySession }).catch(() => {});
  state.pySession = crypto.randomUUID();
  state.pythonOk = false;
}

async function runPython(cell) {
  if (cell.running) {
    // Stop ends the Python process: there is no gentler way to interrupt a cell.
    api('POST', '/api/py/stop', { session: state.pySession }).catch(fail);
    return;
  }
  if (!cell.source.trim()) return;
  if (!allowPython()) return;
  cell.running = true;
  cell.error = null;
  cell.runBtn.textContent = STOP;
  renderOutput(cell);
  // Taken before the wait: the cell can be edited while it runs.
  const ran = stamp(cell);
  try {
    const r = await api('POST', '/api/py/run', { code: cell.source, session: state.pySession, consent: true });
    cell.error = r.error;
    cell.ran = ran;
    cell.printed = [r.stdout, r.text].filter(Boolean).join(r.stdout && !r.stdout.endsWith('\n') ? '\n' : '');
    cell.result = r.arrow ? {
      ...fromArrow(Arrow.tableFromIPC(Uint8Array.from(atob(r.arrow), (c) => c.charCodeAt(0))), Arrow),
      truncated: r.truncated, elapsed_ms: r.elapsed_ms,
    } : null;
  } catch (e) {
    cell.error = e.message;
    cell.printed = '';
    cell.result = null;
  }
  cell.running = false;
  cell.runBtn.textContent = RUN;
  renderOutput(cell);
}

async function run(cell) {
  if (cell.kind === 'python') return runPython(cell);
  if (cell.kind !== 'sql') return;
  if (cell.running) {
    // The button is "Stop" while a query runs.
    api('POST', '/api/cancel', { id: cell.queryId }).catch(fail);
    return;
  }
  const mode = modeOf(cell);
  cell.running = true;
  cell.error = null;
  cell.queryId = crypto.randomUUID();
  cell.runBtn.textContent = STOP;
  renderOutput(cell);
  // Read before anything is awaited: the result belongs to the notebook that started the run.
  const session = state.pySession;
  try {
    if (mode === 'build') cell.source = await buildSql(cell);
    const text = mode === 'genie' ? genieSql(cell) : cell.source;
    if (!text.trim()) throw new Error(mode === 'ask' ? 'Press "Write SQL" first.' : 'Nothing to run.');
    // The session ties the result to this notebook: its Python cells see it as _sqldf.
    // Taken before the wait: the cell can be edited while it runs.
    const ran = stamp(cell);
    cell.result = await query({ sql: text, mode, id: cell.queryId, session });
    cell.ran = ran;
  } catch (e) {
    cell.error = mode === 'genie' && /does not exist/i.test(e.message)
      ? 'The saved answer is gone because ucnb was restarted. Press "Ask again" to fetch it.'
      : e.message;
    cell.result = null;
  }
  cell.running = false;
  cell.runBtn.textContent = RUN;
  renderOutput(cell);
}

function renderOutput(cell) {
  const out = h('div');
  if (cell.running) put(out, h('div', { class: 'meta', role: 'status' }, 'Running…'));
  if (cell.kind === 'python' && cell.printed) put(out, h('pre', { class: 'printed' }, cell.printed));
  if (cell.error) put(out, h('pre', { class: 'error', role: 'alert' }, cell.error));
  if (cell.kind === 'sql' && modeOf(cell) === 'build' && cell.source) {
    put(out, h('details', {}, h('summary', {}, 'SQL this builds'),
      h('pre', {}, cell.source),
      h('button', { class: 'small', onclick: () => setMode(cell, 'sql') }, 'Edit as SQL')));
  }
  if (cell.kind === 'sql' && modeOf(cell) === 'genie' && cell.source) {
    put(out, h('details', {}, h('summary', {}, 'SQL Genie wrote'),
      h('pre', {}, cell.source),
      h('p', { class: 'hint' }, 'This is Databricks SQL. Running it here is free and always current, but only works if DuckDB understands it and can read the tables.'),
      h('button', { class: 'small', onclick: () => setMode(cell, 'sql') }, 'Run this SQL locally')));
  }
  if (cell.result) put(out, resultView(cell));
  cell.outEl.replaceWith(out);
  cell.outEl = out;
}

function resultView(cell) {
  const { columns, rows, truncated, elapsed_ms: ms, kept, total } = cell.result;
  const view = (cell.view ??= cleanChart(cell.ucnb.chart, columns) ? 'chart' : 'table');
  const count = (n) => `${n.toLocaleString()} row${n === 1 ? '' : 's'}`;
  const tab = (v, text) => h('button', {
    'aria-pressed': String(view === v),
    onclick: () => { cell.view = v; renderOutput(cell); },
  }, text);
  const box = h('div', { class: 'result' },
    h('div', { class: 'meta' },
      h('span', { class: 'tabs' }, tab('table', 'Table'), tab('chart', 'Chart'), tab('stats', 'Statistics')),
      kept
        ? `Kept in the file${total > rows.length ? `: the first ${count(rows.length)} of ${total.toLocaleString()}` : `: ${count(rows.length)}`}. Run the cell for current data.`
        : `${count(rows.length)} · ${ms} ms`,
      truncated && h('b', {}, `Stopped at the ${state.status?.max_rows?.toLocaleString() ?? ''} row limit. Add filters or a LIMIT.`)));
  if (view === 'stats') {
    const s = columnStats(columns, rows);
    put(box, gridView(s.columns, s.rows), h('div', { class: 'meta' }, `Worked out from the ${count(rows.length)} shown here.`));
  } else put(box, view === 'chart' ? chartView(cell) : gridView(columns, rows));
  return box;
}

function gridView(columns, rows) {
  const shown = rows.slice(0, MAX_GRID_ROWS);
  const grid = h('div', { class: 'grid', tabindex: 0 },
    h('table', {},
      h('thead', {}, h('tr', {}, columns.map((c) => h('th', { scope: 'col' }, c.name, h('small', {}, c.type))))),
      h('tbody', {}, shown.map((r) => h('tr', {}, r.map((v, i) =>
        h('td', { class: v === null ? 'null' : columns[i].kind === 'number' ? 'num' : '' }, v === null ? 'null' : String(v))))))));
  if (rows.length <= shown.length) return grid;
  return h('div', {}, grid, h('div', { class: 'meta' }, `Showing the first ${MAX_GRID_ROWS} rows. The chart uses more.`));
}

function chartView(cell) {
  const { columns, rows } = cell.result;
  let cfg = cleanChart(cell.ucnb.chart, columns) || autoChart(columns);
  if (!cfg) return h('div', { class: 'meta' }, 'A chart needs at least one number column and one other column.');
  const target = h('div', { class: 'chart' });
  const draw = () => {
    const spec = chartSpec(cfg, columns, rows);
    if (!spec) return;
    vegaEmbed(target, spec, { actions: false, renderer: 'canvas' }).catch((e) => { target.textContent = e.message; });
  };
  const set = (key) => (value) => {
    cfg = cleanChart({ ...cfg, [key]: value || undefined }, columns) || cfg;
    cell.ucnb.chart = cfg;
    markDirty();
    draw();
  };
  const names = columns.map((c) => [c.name]);
  const field = (text, control) => h('label', {}, `${text} `, control);
  requestAnimationFrame(draw);
  return h('div', {},
    h('div', { class: 'chartbar' },
      field('Type', select(MARKS.map((m) => [m]), cfg.mark, set('mark'), 'Chart type')),
      field('Across', select(names, cfg.x, set('x'), 'Horizontal axis')),
      field('Up', select(names, cfg.y, set('y'), 'Vertical axis')),
      field('Summarise', select(AGGS.map((a) => [a]), cfg.agg || 'none', set('agg'), 'Summary')),
      field('Colour by', select([['', '(none)'], ...names], cfg.color || '', set('color'), 'Colour'))),
    target);
}

// ---- Data panel -----------------------------------------------------------
function draggable(el, item) {
  el.draggable = true;
  el.addEventListener('dragstart', (e) => {
    e.stopPropagation();
    e.dataTransfer.setData(DRAG, JSON.stringify(item));
    e.dataTransfer.setData('text/plain', item.column ? quoteIdent(item.column) : fqName(item));
    e.dataTransfer.effectAllowed = 'copy';
  });
}

const plus = (item, name) => h('button', {
  class: 'small', 'aria-label': `Add ${name} to the selected cell`,
  onclick: (e) => { e.preventDefault(); try { addToCell(state.active, item); } catch (err) { fail(err); } },
}, '+');

function treeNode(ref, name, extra) {
  const level = ref.table ? 'table' : ref.schema ? 'schema' : 'catalog';
  const summary = h('summary', {}, h('span', { class: 'name', title: name }, name));
  if (level === 'table') {
    put(summary, plus(ref, name), h('button', {
      class: 'small', 'aria-label': `Column statistics for ${name}`, title: 'Column statistics',
      onclick: (e) => { e.preventDefault(); statsDialog(ref, name); },
    }, 'Σ'));
    draggable(summary, ref);
  }
  const kids = h('div');
  const node = h('details', {}, summary, kids);
  let loaded = false;
  node.addEventListener('toggle', async () => {
    if (!node.open || loaded) return;
    loaded = true;
    kids.replaceChildren(h('span', { class: 'hint' }, 'Loading…'));
    try {
      const rows = level === 'table' ? await columnsOf(ref) : await api('GET', `/api/tree?${new URLSearchParams(ref)}`);
      kids.replaceChildren(...rows.map(([child, type]) => {
        if (level === 'catalog') return treeNode({ ...ref, schema: child }, child);
        if (level === 'schema') return treeNode({ ...ref, table: child }, child);
        const item = { ...ref, column: child, type };
        const col = h('div', { class: 'col' }, h('span', { class: 'name', title: child }, child),
          h('span', { class: 'type' }, type), plus(item, child));
        draggable(col, item);
        return col;
      }));
      if (!rows.length) kids.replaceChildren(h('span', { class: 'hint' }, 'Nothing here.'));
    } catch (e) {
      loaded = false;
      kids.replaceChildren(h('span', { class: 'error' }, e.message));
    }
  });
  return node;
}

/** Each column's type, range, distinct count and empty share, read from the start of the table. */
function statsDialog(table, name) {
  const id = crypto.randomUUID();
  dialog(`Column statistics: ${name}`, (body) => {
    const out = h('div', { class: 'meta', role: 'status' }, 'Reading the table…');
    put(body, out);
    query({ table, id }, '/api/stats')
      .then((r) => out.replaceWith(gridView(r.columns, r.rows),
        h('p', { class: 'hint' }, 'From the first 100,000 rows of the table. Reading them may take a moment on a large remote table.')))
      .catch((e) => out.replaceWith(h('pre', { class: 'error', role: 'alert' }, e.message)));
  });
  // Closing the dialog stops the read.
  $('dlg').addEventListener('close', () => { api('POST', '/api/cancel', { id }).catch(() => {}); }, { once: true });
}

async function loadTree() {
  colCache.clear();
  try {
    const cats = await api('GET', '/api/tree');
    $('tree').replaceChildren(...cats.map(([c]) => treeNode({ catalog: c }, c)));
  } catch (e) {
    $('tree').replaceChildren(h('span', { class: 'error' }, e.message));
  }
}

// ---- connection -----------------------------------------------------------
const connected = (w) => !!w.auth_type && !w.auth_error;
const quoteLit = (text) => `'${String(text).replaceAll("'", "''")}'`;

/** Put text at the cursor of the selected SQL cell. */
function insertText(text) {
  const cell = state.active;
  if (!cell?.cm || modeOf(cell) !== 'sql') throw new Error('Select an SQL cell first.');
  cell.cm.replaceSelection(text);
  cell.cm.focus();
}

const RESULT_FLAGS = [
  'Genie cut this result short; ask for less or add a filter.',
  'Databricks cut this result short; the local copy is incomplete.',
  'Some values did not fit their column types, so every column is text.',
];

/** Sign in to a workspace on Databricks' own page, in a new tab. */
async function browserSignIn(workspace, done) {
  // Opened before the request so the browser treats it as the user's click.
  const tab = window.open('about:blank', '_blank');
  try {
    const { url } = await api('POST', '/api/auth/browser', { workspace });
    if (tab) { tab.opener = null; tab.location = url; } else { throw new Error('Allow pop-ups for this page, then try again.'); }
    toast('Finish signing in on the Databricks tab.');
    for (let i = 0; i < 150; i += 1) {
      await new Promise((r) => { setTimeout(r, 2000); });
      const s = await api('GET', '/api/status');
      const w = s.workspaces.find((x) => x.name === workspace);
      // This attempt's own outcome, whatever an earlier session left behind.
      if (w && w.sign_in !== 'pending') {
        showStatus(s);
        if (w.sign_in !== 'done') throw new Error(w.auth_error || 'The sign-in was not completed.');
        if (w.auth_error) throw new Error(w.auth_error);
        toast(`Connected to ${workspace}.`);
        done();
        loadTree();
        return;
      }
    }
    throw new Error('The sign-in was not finished in time.');
  } catch (e) { tab?.close(); fail(e); refreshStatus(); }
}

/** External sources and built-in functions, listed under the catalog tree. */
function renderExtras(s) {
  const item = (label, title, text, caution = '') => h('div', { class: 'col' },
    h('span', { class: 'name', title }, label),
    h('button', { class: 'small', 'aria-label': `Insert ${label} into the selected SQL cell${caution}`,
      onclick: () => { try { insertText(text); } catch (e) { fail(e); } } }, '+'));
  $('extras').replaceChildren();
  put($('extras'),
    !!s.sources.length && h('h2', {}, 'Sources'),
    s.sources.flatMap((x) => [item(x.ready ? x.name : `${x.name} (not ready)`, `${x.kind}: ${x.scope}`,
      // A file source is read by its address; a database by its catalog, whose tables are in the
      // tree; Redshift lists no tables and is sent its own SQL.
      x.kind === 'redshift' ? `redshift_query(${quoteLit(x.name)}, 'SELECT ')`
        : x.database ? `${quoteIdent(x.name)}.` : quoteLit(x.scope),
      x.kind === 'redshift' ? '. Read-only mode does not apply to Redshift.' : ''),
    // Redshift runs whatever SQL it is sent: said in plain sight, not in a tooltip.
    x.kind === 'redshift' && h('span', { class: 'hint warn' },
      'Read-only mode does not apply: Redshift permissions decide what its queries may change.')]),
    !!s.functions.length && h('h2', {}, 'Functions'),
    s.functions.map(([name, help]) => item(name, help, `${name}(`)));
}

function showStatus(s) {
  const before = state.status;
  state.status = s;
  const conn = $('conn');
  const all = s.workspaces;
  const up = all.filter(connected);
  const ok = up.length === all.length && s.sources.every((x) => x.ready);
  renderExtras(s);
  conn.textContent = !all.length ? 'Local DuckDB'
    : all.length === 1 ? (ok ? `Connected (${all[0].auth_type})` : 'Not connected')
    : `${up.length} of ${all.length} workspaces connected`;
  if (up.length === all.length && !ok) conn.textContent += ' · a source is not ready';
  conn.className = ok ? 'ok' : 'bad';
  for (const b of document.querySelectorAll('.needs-ws')) b.disabled = !all.length;
  for (const b of document.querySelectorAll('.needs-genie')) b.hidden = !s.genie.length;
  for (const b of document.querySelectorAll('.needs-python')) b.hidden = !s.python;
  for (const b of document.querySelectorAll('.needs-jobs')) b.hidden = !s.jobs;
  // Ask cells show whether a model is available, so redraw if that changed.
  if (before && (!!before.ai !== !!s.ai || before.genie.join() !== s.genie.join())) renderAll();
}

async function refreshStatus() {
  try { showStatus(await api('GET', '/api/status')); } catch (e) { fail(e); }
}

function connectionDialog() {
  const s = state.status || { workspaces: [] };
  dialog('Connection', (body, close) => {
    const line = (k, v) => h('div', {}, h('b', {}, `${k}: `), v);
    put(body, line('Writes', s.read_only ? 'Off (read-only)' : 'Allowed in SQL cells'));
    if (s.network.mode === 'enforce') put(body, line('SQL can reach only', s.network.allowed.join(', ') || 'nothing'));
    for (const src of s.sources) {
      put(body, h('fieldset', {},
        h('legend', {}, `Source: ${src.name} ${src.ready ? '✓' : '✕'}`),
        line('Reads', `${src.kind} under ${src.scope}`),
        src.error && h('pre', { class: 'error' }, src.error),
        h('div', { class: 'row' }, h('button', { type: 'button', onclick: async () => {
          try {
            showStatus(await api('POST', '/api/sources/connect', { name: src.name }));
            toast(`${src.name} is ready.`);
            close();
          } catch (e) { fail(e); refreshStatus(); }
        } }, 'Look up its credential again'))));
    }
    if (!s.workspaces.length) {
      put(body, line('Mode', 'Local DuckDB only (no workspace in the config)'));
      return;
    }
    const act = async (payload) => {
      try {
        showStatus(await api('POST', '/api/auth/connect', payload));
        toast(`Connected to ${payload.workspace}.`);
        close();
        loadTree();
      } catch (e) { fail(e); refreshStatus(); }
    };
    put(body, h('p', { class: 'hint' }, 'Normally you sign in once with "databricks auth login" and ucnb keeps each token fresh. You can also paste a token; it is held in memory only and is not refreshed.'));
    for (const w of s.workspaces) {
      const token = h('input', { type: 'password', autocomplete: 'off', placeholder: `Token for ${w.name}`, 'aria-label': `Databricks token for ${w.name}` });
      put(body, h('fieldset', {},
        h('legend', {}, `${w.name} ${connected(w) ? '✓' : '✕'}`),
        line('Workspace', w.host),
        line('Catalogs', w.catalogs.join(', ')),
        w.auth_type && line('Signed in with', w.auth_type),
        w.auth_error && h('pre', { class: 'error' }, w.auth_error),
        h('div', { class: 'row' }, token,
          h('button', { type: 'button', class: 'primary', onclick: () => act({ workspace: w.name, token: token.value }) }, 'Use token'),
          h('button', { type: 'button', onclick: () => act({ workspace: w.name }) }, 'Retry sign-in')),
        h('div', { class: 'row' }, h('button', { type: 'button', class: 'primary', onclick: () => browserSignIn(w.name, close) }, 'Sign in with browser'))));
    }
  });
}

// ---- toolbar --------------------------------------------------------------
const okToDiscard = () => !state.dirty || confirm('Discard unsaved changes?');

function pathDialog(title, action, extra) {
  dialog(title, (body, close) => {
    const names = state.status.workspaces.map((w) => [w.name]);
    let workspace = names[0][0];
    const path = h('input', { type: 'text', placeholder: '/Users/you@example.com/notebook', 'aria-label': 'Workspace path' });
    const go = h('button', { type: 'button', class: 'primary', onclick: async () => {
      go.disabled = true;
      try { await action(path.value.trim(), workspace); close(); } catch (e) { fail(e); }
      go.disabled = false;
    } }, title);
    put(body, 
      names.length > 1 && h('label', { class: 'row' }, 'Workspace ', select(names, workspace, (v) => { workspace = v; }, 'Workspace')),
      h('div', { class: 'row' }, path), extra?.(), h('div', { class: 'row' }, go));
  });
}

$('btn-new').onclick = () => { if (okToDiscard()) loadNotebook({ cells: [] }, 'untitled.ipynb'); };

$('btn-open').onclick = async () => {
  try {
    const names = await api('GET', '/api/notebooks');
    dialog('Open notebook', (body, close) => {
      put(body, names.length
        ? h('ul', {}, names.map((n) => h('li', {}, h('button', { type: 'button', onclick: async () => {
            if (!okToDiscard()) return;
            try { loadNotebook(await api('GET', `/api/notebooks/${encodeURIComponent(n)}`), n); close(); } catch (e) { fail(e); }
          } }, n))))
        : h('p', { class: 'hint' }, 'No .ipynb files in the notebook folder yet.'));
    });
  } catch (e) { fail(e); }
};

$('btn-save').onclick = async () => {
  try {
    const name = notebookName();
    await api('PUT', `/api/notebooks/${encodeURIComponent(name)}`, toDto());
    state.dirty = false;
    toast(`Saved ${name}`);
  } catch (e) { fail(e); }
};

$('btn-import').onclick = () => { if (okToDiscard()) $('file').click(); };
$('file').onchange = async (e) => {
  const file = e.target.files[0];
  e.target.value = '';
  if (!file) return;
  try {
    loadNotebook(await api('POST', '/api/ipynb/parse', JSON.parse(await file.text())), file.name);
  } catch (err) { fail(err); }
};

$('btn-export').onclick = async () => {
  try {
    const doc = await api('POST', '/api/ipynb/render', toDto());
    const url = URL.createObjectURL(new Blob([JSON.stringify(doc, null, 1)], { type: 'application/x-ipynb+json' }));
    h('a', { href: url, download: notebookName() }).click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch (e) { fail(e); }
};

// The day's job runs, from the run history: read again every few seconds while open.
$('btn-jobs').onclick = () => {
  const date = h('input', { type: 'date', 'aria-label': 'Day (UTC)', value: new Date().toISOString().slice(0, 10) });
  const failed = h('input', { type: 'checkbox' });
  const text = h('input', { type: 'text', placeholder: 'Filter by job, status or reason', 'aria-label': 'Filter' });
  const note = h('p', { class: 'hint', role: 'status' }, 'Reading…');
  const out = h('div', { class: 'jobs' });
  let day = null;
  const draw = () => {
    if (!day) return;
    const rows = jobRows(day, { failed: failed.checked, text: text.value });
    out.replaceChildren(
      ...day.problems.map((p) => h('p', { class: 'hint warn' }, p)),
      rows.length
        ? h('table', {},
            h('thead', {}, h('tr', {}, ['Job', 'Status', 'Started (UTC)', 'Seconds', 'Peak MB', 'Reason'].map((c) => h('th', { scope: 'col' }, c)))),
            h('tbody', {}, rows.map((r) => h('tr', { class: r.bad ? 'bad' : '' },
              h('td', {}, r.job), h('td', {}, r.status), h('td', {}, r.started),
              h('td', { class: 'num' }, String(r.seconds)), h('td', { class: 'num' }, String(r.peak)),
              h('td', { title: r.message }, r.message)))))
        : h('p', { class: 'hint' }, day.runs.length + day.expected.length ? 'Nothing matches the filter.' : 'No runs on this day.'));
  };
  const load = async () => {
    try {
      day = await api('GET', `/api/jobs/status?date=${encodeURIComponent(date.value)}`);
      note.textContent = `Read at ${new Date().toLocaleTimeString()}${every ? `; read again every ${every} seconds` : ''}`;
      draw();
    } catch (e) { note.textContent = e.message || String(e); }
  };
  const every = state.status.jobs.refresh && Math.max(5, state.status.jobs.refresh);
  date.onchange = load;
  failed.onchange = draw;
  text.oninput = draw;
  dialog('Jobs', (body) => put(body,
    h('div', { class: 'row' }, date, h('label', {}, failed, ' Failures only'), text,
      h('button', { type: 'button', onclick: load }, 'Read again')),
    note, out));
  load();
  const timer = every ? setInterval(load, every * 1000) : null;
  $('dlg').addEventListener('close', () => clearInterval(timer), { once: true });
};

$('btn-dbx-open').onclick = () => {
  if (!okToDiscard()) return;
  pathDialog('Open from Databricks', async (path, workspace) => {
    loadNotebook(await api('POST', '/api/databricks/open', { workspace, path }), `${path.split('/').pop() || 'notebook'}.ipynb`);
  });
};

$('btn-dbx-save').onclick = () => {
  const overwrite = h('input', { type: 'checkbox' });
  pathDialog('Save to Databricks', async (path, workspace) => {
    await api('POST', '/api/databricks/save', { workspace, path, notebook: toDto(), overwrite: overwrite.checked });
    toast(`Saved to ${path} in ${workspace}`);
  }, () => h('label', {}, overwrite, ' Replace the notebook if it already exists'));
};

$('conn').onclick = connectionDialog;

for (const btn of document.querySelectorAll('[data-add]')) {
  btn.onclick = () => {
    const kind = btn.dataset.add;
    const cell = kind === 'markdown' || kind === 'python' ? newCell(kind) : newCell('sql', kind);
    state.cells.push(cell);
    markDirty();
    $('cells').append(renderCell(cell));
    setActive(cell);
    cell.el.scrollIntoView({ block: 'nearest' });
    (cell.cm ?? cell.el.querySelector('textarea') ?? cell.el.querySelector('button'))?.focus();
  };
}

$('keep-out').onchange = markDirty;

window.addEventListener('beforeunload', (e) => { if (state.dirty) e.preventDefault(); });

await refreshStatus();
loadTree();
setInterval(refreshStatus, 60_000);
