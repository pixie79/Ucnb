// Pure helpers shared by the app and its tests (run with `node --test`).

export const MARKS = ['bar', 'line', 'area', 'point'];
export const AGGS = ['none', 'sum', 'mean', 'min', 'max', 'count'];
export const MAX_POINTS = 5000;

export const quoteIdent = (s) => `"${String(s).replaceAll('"', '""')}"`;
export const fqName = (t) => [t.catalog, t.schema, t.table].map(quoteIdent).join('.');
export const sameTable = (a, b) =>
  !!a && !!b && a.catalog === b.catalog && a.schema === b.schema && a.table === b.table;

/** Is a DuckDB type name (from information_schema) numeric? */
export const isNumericType = (type) =>
  /^(TINYINT|SMALLINT|INTEGER|BIGINT|HUGEINT|UTINYINT|USMALLINT|UINTEGER|UBIGINT|UHUGEINT|FLOAT|DOUBLE|REAL|DECIMAL|NUMERIC)/i.test(type);

/** A sensible first chart for a result, or null if nothing is chartable. */
export function autoChart(columns) {
  const y = columns.find((c) => c.kind === 'number');
  if (!y) return null;
  const x =
    columns.find((c) => c.kind === 'temporal') ||
    columns.find((c) => c.kind === 'string') ||
    columns.find((c) => c !== y);
  if (!x) return null;
  return { mark: x.kind === 'temporal' ? 'line' : 'bar', x: x.name, y: y.name };
}

/** Keep only known chart settings that refer to real columns. */
export function cleanChart(cfg, columns) {
  if (!cfg || typeof cfg !== 'object') return null;
  const has = (n) => typeof n === 'string' && columns.some((c) => c.name === n);
  if (!MARKS.includes(cfg.mark) || !has(cfg.x) || !has(cfg.y)) return null;
  const out = { mark: cfg.mark, x: cfg.x, y: cfg.y };
  if (has(cfg.color)) out.color = cfg.color;
  if (AGGS.includes(cfg.agg) && cfg.agg !== 'none') out.agg = cfg.agg;
  return out;
}

const num = (v) => (v === null || v === '' ? null : Number(v));

/**
 * A Vega-Lite spec for `cfg` over a query result. The spec is always built
 * here from validated settings; nothing from a notebook file is passed to
 * Vega as-is. Data fields are renamed x/y/c so odd column names are safe.
 */
export function chartSpec(rawCfg, columns, rows) {
  const cfg = cleanChart(rawCfg, columns);
  if (!cfg) return null;
  const idx = (n) => columns.findIndex((c) => c.name === n);
  const [xi, yi, ci] = [idx(cfg.x), idx(cfg.y), cfg.color ? idx(cfg.color) : -1];
  const xKind = columns[xi].kind;
  const values = rows.slice(0, MAX_POINTS).map((r) => {
    const d = { x: xKind === 'number' ? num(r[xi]) : r[xi], y: num(r[yi]) };
    if (ci >= 0) d.c = r[ci] === null ? null : String(r[ci]);
    return d;
  });
  const continuous = cfg.mark !== 'bar';
  const x = { field: 'x', title: cfg.x };
  if (xKind === 'temporal') x.type = 'temporal';
  else if (xKind === 'number' && continuous) x.type = 'quantitative';
  else Object.assign(x, { type: 'nominal', sort: null });
  const y = { field: 'y', type: 'quantitative', title: cfg.y };
  if (cfg.agg) Object.assign(y, { aggregate: cfg.agg, title: `${cfg.agg} of ${cfg.y}` });
  const encoding = { x, y };
  if (ci >= 0) encoding.color = { field: 'c', type: 'nominal', title: cfg.color };
  return {
    $schema: 'https://vega.github.io/schema/vega-lite/v6.json',
    data: { values },
    mark: { type: cfg.mark, tooltip: true },
    encoding,
    width: 'container',
    height: 320,
  };
}

/**
 * Body for POST /api/build from a Build cell's state. `isNumeric(column)`
 * says whether a filter value should be sent as a number.
 */
export function buildRequest(b, isNumeric = () => false) {
  const filters = (b.filters || []).map((f) => {
    const out = { column: f.column, op: f.op };
    if (f.op !== 'is_null' && f.op !== 'not_null') {
      const raw = String(f.value ?? '').trim();
      // Numbers go as numbers so `amount > 5` compares numerically.
      out.value = isNumeric(f.column) && raw !== '' && Number.isFinite(Number(raw)) ? Number(raw) : raw;
    }
    return out;
  });
  const req = { table: b.table, dimensions: b.dimensions || [], measures: b.measures || [], filters };
  const limit = Number.parseInt(b.limit, 10);
  if (Number.isInteger(limit) && limit > 0) req.limit = limit;
  return req;
}

// ---- Arrow results --------------------------------------------------------

const SAFE = BigInt(Number.MAX_SAFE_INTEGER);
const bigintSafe = (k, v) => (typeof v === 'bigint' ? v.toString() : v);

/** Put the decimal point into an unscaled integer string: ("-1250", 2) -> "-12.50". */
export function scaleDecimal(digits, scale) {
  if (!scale) return digits;
  const neg = digits.startsWith('-');
  const body = (neg ? digits.slice(1) : digits).padStart(scale + 1, '0');
  return `${neg ? '-' : ''}${body.slice(0, -scale)}.${body.slice(-scale)}`;
}

/** A time of day from a count of units, where unit 0..3 is s, ms, us, ns. */
export function formatTime(value, unit) {
  const perSecond = 1000n ** BigInt(unit);
  const total = BigInt(value);
  const secs = total / perSecond;
  const two = (n) => String(n).padStart(2, '0');
  const frac = unit ? `.${String(total % perSecond).padStart(3 * unit, '0')}`.replace(/\.?0+$/, '') : '';
  return `${two(secs / 3600n)}:${two((secs / 60n) % 60n)}:${two(secs % 60n)}${frac}`;
}

/**
 * Turn an Arrow table into what the grid and charts use: column info plus
 * rows of plain values. Exact where JS can be exact; anything a JS number
 * would corrupt (decimals, 64-bit integers past 2^53) stays as text.
 */
export function fromArrow(table, Arrow) {
  const T = Arrow.DataType;
  const columns = [];
  const readers = table.schema.fields.map((f, i) => {
    const t = f.type;
    const vec = table.getChildAt(i);
    let kind = 'string';
    let type = String(t);
    let conv = (v) => (typeof v === 'object' ? JSON.stringify(v, bigintSafe) : String(v));
    if (T.isInt(t)) {
      kind = 'number';
      conv = (v) => (typeof v !== 'bigint' ? v : v <= SAFE && v >= -SAFE ? Number(v) : v.toString());
    } else if (T.isFloat(t)) {
      kind = 'number';
      conv = (v) => v;
    } else if (T.isDecimal(t)) {
      kind = 'number';
      type = `Decimal(${t.precision}, ${t.scale})`;
      conv = (v) => scaleDecimal(String(v), t.scale);
    } else if (T.isDate(t)) {
      kind = 'temporal';
      conv = (v) => new Date(Number(v)).toISOString().slice(0, 10);
    } else if (T.isTimestamp(t)) {
      kind = 'temporal';
      // No zone on the type means a wall-clock time: show it as written.
      const tail = t.timezone ? 'Z' : '';
      conv = (v) => new Date(Number(v)).toISOString().replace(/(\.000)?Z$/, tail);
    } else if (T.isTime(t)) {
      conv = (v) => formatTime(v, t.unit);
    } else if (T.isBool(t)) {
      kind = 'boolean';
      conv = (v) => v;
    } else if (T.isUtf8(t) || T.isLargeUtf8?.(t)) {
      conv = (v) => v;
    } else if (T.isBinary(t)) {
      conv = (v) => `0x${Array.from(v.subarray(0, 32), (b) => b.toString(16).padStart(2, '0')).join('')}${v.length > 32 ? '…' : ''}`;
    }
    columns.push({ name: f.name, type, kind });
    return (row) => {
      const v = vec.get(row);
      return v === null || v === undefined ? null : conv(v);
    };
  });
  const rows = Array.from({ length: table.numRows }, (_, r) => readers.map((read) => read(r)));
  return { columns, rows };
}

// ---- Markdown -------------------------------------------------------------

const INLINE = /`([^`]+)`|\*\*([^*]+)\*\*|\*([^*\s][^*]*)\*|\[([^\]]+)\]\(([^)\s]+)\)/g;

/** Inline Markdown as spans. A link keeps its address only if it is a web or mail one. */
export function markdownSpans(text) {
  const out = [];
  let last = 0;
  const plain = (s) => { if (s) out.push({ t: 'text', text: s }); };
  for (const m of text.matchAll(INLINE)) {
    plain(text.slice(last, m.index));
    last = m.index + m[0].length;
    if (m[1] !== undefined) out.push({ t: 'code', text: m[1] });
    else if (m[2] !== undefined) out.push({ t: 'b', text: m[2] });
    else if (m[3] !== undefined) out.push({ t: 'i', text: m[3] });
    else if (/^(https?:\/\/|mailto:)/i.test(m[5])) out.push({ t: 'link', text: m[4], href: m[5] });
    else plain(m[0]);
  }
  plain(text.slice(last));
  return out;
}

/**
 * Markdown as a list of blocks for the page to build with DOM calls: nothing
 * here is ever HTML, so a notebook file cannot inject markup.
 * shortcut: headings, paragraphs, lists, quotes, rules and code only (no tables,
 * nesting or images); switch to a real parser if notebooks need more.
 */
export function markdownBlocks(text) {
  const blocks = [];
  const lines = String(text).replaceAll('\r\n', '\n').split('\n');
  let para = [];
  // The list that the next item joins; a blank line does not end it, anything else does.
  let list = null;
  const flush = () => { if (para.length) blocks.push({ type: 'p', spans: markdownSpans(para.join(' ')) }); para = []; };
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    let m;
    if ((m = /^\s*(?:([-*+])|\d+[.)])\s+(.*)$/.exec(line))) {
      flush();
      const type = m[1] ? 'ul' : 'ol';
      if (list?.type !== type) blocks.push((list = { type, items: [] }));
      list.items.push(markdownSpans(m[2]));
      continue;
    }
    if (!line.trim()) { flush(); continue; }
    list = null;
    if (/^\s*```/.test(line)) {
      flush();
      const code = [];
      for (i += 1; i < lines.length && !/^\s*```/.test(lines[i]); i += 1) code.push(lines[i]);
      blocks.push({ type: 'code', text: code.join('\n') });
    } else if ((m = /^(#{1,6})\s+(.*)$/.exec(line))) {
      flush();
      blocks.push({ type: 'h', level: m[1].length, spans: markdownSpans(m[2].replace(/\s+#+\s*$/, '')) });
    } else if (/^\s*(---+|\*\*\*+)\s*$/.test(line)) {
      flush();
      blocks.push({ type: 'hr' });
    } else if ((m = /^>\s?(.*)$/.exec(line))) {
      flush();
      blocks.push({ type: 'quote', spans: markdownSpans(m[1]) });
    } else {
      para.push(line.trim());
    }
  }
  flush();
  return blocks;
}

// ---- Column statistics ----------------------------------------------------

/**
 * Order two numbers exactly. A value JS cannot hold (a 64-bit integer, a decimal)
 * arrives as text and is compared digit by digit, never through Number.
 */
/**
 * The Jobs page's rows: the day's runs, then what the schedules add. `failed`
 * keeps what `ucnb jobs status --failed` keeps; `text` is looked for in the
 * job, status and reason.
 */
export function jobRows(day, { failed = false, text = '' } = {}) {
  const row = (r, ran) => ({
    job: r.job ?? '',
    status: r.status ?? '',
    started: String(r.started ?? '').slice(11, 19),
    seconds: r.seconds ?? '',
    peak: r.peak_memory_mb ?? '',
    message: String(r.message ?? '').replace(/\s+/g, ' ').trim(),
    bad: ran ? r.status !== 'ok' : r.status === 'missed',
  });
  const want = text.trim().toLowerCase();
  return [...day.runs.map((r) => row(r, true)), ...day.expected.map((r) => row(r, false))]
    .filter((r) => (!failed || r.bad)
      && (!want || `${r.job} ${r.status} ${r.message}`.toLowerCase().includes(want)));
}

export function compareNumbers(a, b) {
  if (typeof a === 'number' && typeof b === 'number') return a - b;
  const parts = (v) => {
    const m = /^(-?)(\d*)\.?(\d*)$/.exec(String(v));
    return m && { neg: m[1] === '-', int: m[2].replace(/^0+(?=\d)/, ''), frac: m[3].replace(/0+$/, '') };
  };
  const [x, y] = [parts(a), parts(b)];
  // Not plain digits (1e21, NaN): fall back to the nearest number.
  if (!x || !y) return Number(a) - Number(b);
  const zero = (p) => !/[1-9]/.test(p.int + p.frac);
  if (x.neg !== y.neg) return zero(x) && zero(y) ? 0 : x.neg ? -1 : 1;
  const size = x.int.length - y.int.length
    || (x.int < y.int ? -1 : x.int > y.int ? 1 : 0)
    || (x.frac < y.frac ? -1 : x.frac > y.frac ? 1 : 0);
  return x.neg ? -size : size;
}

/** A summary of each column of a result already in the page, shaped like a result itself. */
export function columnStats(columns, rows) {
  const out = columns.map((c, i) => {
    const values = rows.map((r) => r[i]).filter((v) => v !== null);
    const numeric = c.kind === 'number';
    const less = (a, b) => (numeric ? compareNumbers(a, b) < 0 : String(a) < String(b));
    let [min, max, sum] = [null, null, 0];
    for (const v of values) {
      if (min === null || less(v, min)) min = v;
      if (max === null || less(max, v)) max = v;
      if (numeric) sum += Number(v);
    }
    return [
      c.name, c.type, values.length, rows.length - values.length,
      new Set(values.map(String)).size, min === null ? null : String(min), max === null ? null : String(max),
      numeric && values.length ? Number((sum / values.length).toPrecision(6)) : null,
    ];
  });
  const col = (name, kind) => ({ name, type: '', kind });
  return {
    columns: [col('column', 'string'), col('type', 'string'), col('values', 'number'), col('empty', 'number'),
      col('distinct', 'number'), col('min', 'string'), col('max', 'string'), col('mean', 'number')],
    rows: out,
  };
}

// ---- Results kept in the file ---------------------------------------------

export const KEPT_ROWS = 200;

/** What a notebook file keeps of a cell's result: its first rows and anything printed. */
export function keptOutput(result, printed) {
  const out = {};
  if (result) {
    Object.assign(out, {
      columns: result.columns, rows: result.rows.slice(0, KEPT_ROWS),
      truncated: !!result.truncated, total: result.total ?? result.rows.length,
    });
  }
  if (printed) out.text = printed;
  return Object.keys(out).length ? out : undefined;
}

// ---- Autocomplete ---------------------------------------------------------

const NAME = '"(?:[^"]|"")*"|[A-Za-z_][\\w$]*';
const PATH = `((?:(?:${NAME})\\s*\\.\\s*)*)`;
// A name still being typed is bare, or quoted and not yet closed.
const BARE_TAIL = new RegExp(`${PATH}([A-Za-z_][\\w$]*)?$`);
const OPEN_TAIL = new RegExp(`${PATH}("(?:[^"]|"")*)$`);
const unquote = (s) => (s.startsWith('"') ? s.replace(/^"|"$/g, '').replaceAll('""', '"') : s);
const names = (text) => [...text.matchAll(new RegExp(NAME, 'g'))].map((m) => unquote(m[0]));

/**
 * What is being typed at the end of `before` (the line up to the cursor): the
 * dotted names already written (`path`), the part-typed name (`prefix`) and
 * where that part starts. Null when there is nothing to complete.
 */
export function completionAt(before) {
  // An odd number of quotes means the cursor is inside one; otherwise the last quote closed a name.
  const open = (before.match(/"/g) || []).length % 2 === 1;
  const m = (open ? OPEN_TAIL : BARE_TAIL).exec(before);
  if (!m) return null;
  const path = names(m[1]);
  const typed = m[2] ?? '';
  if (!path.length && !typed) return null;
  // A quoted name may still be open: `"my ta` completes as well as `"my table"`.
  const prefix = typed.startsWith('"') ? typed.slice(1).replace(/"$/, '').replaceAll('""', '"') : typed;
  return { path, prefix, from: before.length - typed.length };
}

/** The tables a query names in full, each with the alias it gives one (or the table's own name). */
export function tablesIn(sql) {
  const ref = new RegExp(`(${NAME})\\s*\\.\\s*(${NAME})\\s*\\.\\s*(${NAME})(?:\\s+(?:AS\\s+)?(${NAME}))?`, 'gi');
  const STOP = /^(where|on|join|inner|left|right|full|cross|group|order|limit|having|union|using|natural|qualify|window|as)$/i;
  return [...sql.matchAll(ref)].map((m) => {
    const [catalog, schema, table] = [m[1], m[2], m[3]].map(unquote);
    const alias = m[4] && !STOP.test(m[4]) ? unquote(m[4]) : table;
    return { catalog, schema, table, alias };
  });
}

/** Candidates that fit what was typed: those starting with it first, then those containing it. */
export function rankCompletions(candidates, prefix, limit = 50) {
  const p = prefix.toLowerCase();
  const seen = new Set();
  const unique = candidates.filter((c) => !seen.has(c.text) && seen.add(c.text));
  const starts = unique.filter((c) => c.label.toLowerCase().startsWith(p));
  const within = p ? unique.filter((c) => !c.label.toLowerCase().startsWith(p) && c.label.toLowerCase().includes(p)) : [];
  return [...starts, ...within].slice(0, limit);
}
