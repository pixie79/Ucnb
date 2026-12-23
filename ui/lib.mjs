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
