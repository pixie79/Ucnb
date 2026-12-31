import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createRequire } from 'node:module';
import {
  autoChart, buildRequest, chartSpec, cleanChart, formatTime, fqName, fromArrow, isNumericType,
  scaleDecimal, columnStats, compareNumbers, completionAt, keptOutput, markdownBlocks, markdownSpans,
  jobRows, rankCompletions, tablesIn,
} from './lib.mjs';

test('the Jobs page lists runs then what the schedules add, and filters them', () => {
  const day = {
    runs: [
      { job: 'trading/positions', status: 'ok', started: '2026-12-31 06:15:02', seconds: 41.3, peak_memory_mb: 812 },
      { job: 'risk/exposure', status: 'error', started: '2026-12-31T06:20:01Z', seconds: 3.9, message: 'Catalog Error:\n  no table' },
    ],
    expected: [
      { job: 'risk/report', status: 'missed', started: '2026-12-31 06:25:00', message: 'no record of the run due: 06:25' },
      { job: 'risk/late', status: 'scheduled', started: '2026-12-31 22:00:00', message: '' },
      { job: 'risk/odd', status: 'unknown', started: null, message: 'its schedule cannot be read' },
    ],
  };
  const all = jobRows(day);
  assert.deepEqual(all.map((r) => r.started), ['06:15:02', '06:20:01', '06:25:00', '22:00:00', '']);
  assert.equal(all[1].message, 'Catalog Error: no table');
  assert.deepEqual(all.map((r) => r.bad), [false, true, true, false, false]);
  assert.deepEqual(jobRows(day, { failed: true }).map((r) => r.job), ['risk/exposure', 'risk/report']);
  assert.deepEqual(jobRows(day, { text: ' RISK/re ' }).map((r) => r.job), ['risk/report']);
  assert.deepEqual(jobRows(day, { text: 'catalog' }).map((r) => r.job), ['risk/exposure']);
});

const Arrow = createRequire(import.meta.url)('./vendor/arrow.min.js');

const cols = [
  { name: 'region', kind: 'string' },
  { name: 'day', kind: 'temporal' },
  { name: 'amount', kind: 'number' },
];
const rows = [
  ['north', '2026-01-01', '10.50'],
  ['south', '2026-01-02', 7],
  [null, '2026-01-03', null],
];

test('autoChart prefers time on x and a number on y', () => {
  assert.deepEqual(autoChart(cols), { mark: 'line', x: 'day', y: 'amount' });
  assert.deepEqual(autoChart([cols[0], cols[2]]), { mark: 'bar', x: 'region', y: 'amount' });
  assert.equal(autoChart([cols[0]]), null);
  assert.equal(autoChart([cols[2]]), null);
});

test('chartSpec converts decimals sent as text and keeps nulls', () => {
  const spec = chartSpec({ mark: 'bar', x: 'region', y: 'amount', agg: 'sum' }, cols, rows);
  assert.deepEqual(spec.data.values, [
    { x: 'north', y: 10.5 },
    { x: 'south', y: 7 },
    { x: null, y: null },
  ]);
  assert.equal(spec.encoding.x.type, 'nominal');
  assert.equal(spec.encoding.y.aggregate, 'sum');
  assert.equal(spec.mark.type, 'bar');
  const line = chartSpec({ mark: 'line', x: 'day', y: 'amount', color: 'region' }, cols, rows);
  assert.equal(line.encoding.x.type, 'temporal');
  assert.equal(line.encoding.color.field, 'c');
  assert.equal(line.data.values[0].c, 'north');
});

test('settings from a file cannot smuggle anything into the spec', () => {
  const hostile = {
    mark: 'bar', x: 'region', y: 'amount', agg: 'evil', color: 'nope',
    data: { url: 'http://x' }, transform: [{ calculate: 'alert(1)' }], $schema: 'x',
  };
  assert.deepEqual(cleanChart(hostile, cols), { mark: 'bar', x: 'region', y: 'amount' });
  const spec = chartSpec(hostile, cols, rows);
  assert.equal(spec.transform, undefined);
  assert.equal(spec.data.url, undefined);
  assert.equal(chartSpec({ mark: 'pie', x: 'region', y: 'amount' }, cols, rows), null);
  assert.equal(chartSpec({ mark: 'bar', x: 'gone', y: 'amount' }, cols, rows), null);
  assert.equal(chartSpec(null, cols, rows), null);
});

test('buildRequest shapes filters and limit for the server', () => {
  const spec = {
    table: { catalog: 'c', schema: 's', table: 't' },
    dimensions: ['region'],
    measures: [{ agg: 'sum', column: 'amount' }],
    filters: [
      { column: 'amount', op: 'gt', value: ' 5 ' },
      { column: 'region', op: 'eq', value: '5' },
      { column: 'note', op: 'is_null', value: 'ignored' },
    ],
    limit: '25',
  };
  const req = buildRequest(spec, (c) => c === 'amount');
  assert.deepEqual(req.filters, [
    { column: 'amount', op: 'gt', value: 5 },
    { column: 'region', op: 'eq', value: '5' },
    { column: 'note', op: 'is_null' },
  ]);
  assert.equal(req.limit, 25);
  assert.equal(buildRequest({ table: {}, limit: 'abc' }).limit, undefined);
});

test('names and types', () => {
  assert.equal(fqName({ catalog: 'a', schema: 'b"c', table: 'd' }), '"a"."b""c"."d"');
  assert.ok(isNumericType('DECIMAL(18,2)') && isNumericType('bigint'));
  assert.ok(!isNumericType('VARCHAR') && !isNumericType('DATE'));
});

test('decimals and times are formatted exactly', () => {
  assert.equal(scaleDecimal('-1250', 2), '-12.50');
  assert.equal(scaleDecimal('5', 2), '0.05');
  assert.equal(scaleDecimal('-5', 3), '-0.005');
  assert.equal(scaleDecimal('123', 0), '123');
  assert.equal(scaleDecimal('170141183460469231731687303715884105727', 4), '17014118346046923173168730371588410.5727');
  assert.equal(formatTime(3723000000n, 2), '01:02:03');
  assert.equal(formatTime(3723500000n, 2), '01:02:03.5');
  assert.equal(formatTime(59, 0), '00:00:59');
});

test('fromArrow keeps values exact through an IPC round trip', () => {
  const big = 9007199254740993n;
  const day = Date.UTC(2026, 0, 2);
  const built = new Arrow.Table({
    i: Arrow.vectorFromArray([1, null], new Arrow.Int32()),
    big: Arrow.vectorFromArray([big, 7n], new Arrow.Int64()),
    f: Arrow.vectorFromArray([1.5, -2], new Arrow.Float64()),
    s: Arrow.vectorFromArray(['a', '<b>'], new Arrow.Utf8()),
    b: Arrow.vectorFromArray([true, false], new Arrow.Bool()),
    d: Arrow.vectorFromArray([day, day], new Arrow.DateDay()),
    ts: Arrow.vectorFromArray([day + 3723500, day], new Arrow.TimestampMillisecond()),
  });
  const { columns, rows } = fromArrow(Arrow.tableFromIPC(Arrow.tableToIPC(built, 'stream')), Arrow);
  assert.deepEqual(columns.map((c) => c.kind), ['number', 'number', 'number', 'string', 'boolean', 'temporal', 'temporal']);
  assert.deepEqual(rows[0], [1, '9007199254740993', 1.5, 'a', true, '2026-01-02', '2026-01-02T01:02:03.500']);
  assert.deepEqual(rows[1], [null, 7, -2, '<b>', false, '2026-01-02', '2026-01-02T00:00:00']);
});

test('markdown becomes blocks and spans, never markup', () => {
  const blocks = markdownBlocks('# Title #\n\nSome **bold**, *slanted* and `code`\nwith a [link](https://example.com).\n\n- one\n- two\n\n1. first\n\n> quoted\n\n---\n```\n<b>raw</b>\n```\n<script>alert(1)</script>');
  assert.deepEqual(blocks.map((b) => b.type), ['h', 'p', 'ul', 'ol', 'quote', 'hr', 'code', 'p']);
  assert.equal(blocks[0].level, 1);
  assert.deepEqual(blocks[0].spans, [{ t: 'text', text: 'Title' }]);
  assert.deepEqual(blocks[1].spans.filter((s) => s.t !== 'text'), [
    { t: 'b', text: 'bold' }, { t: 'i', text: 'slanted' }, { t: 'code', text: 'code' },
    { t: 'link', text: 'link', href: 'https://example.com' },
  ]);
  assert.equal(blocks[2].items.length, 2);
  // Long text parses in one pass: this took seconds when each block rescanned the rest.
  const started = Date.now();
  assert.equal(markdownBlocks('# h\n\ntext\n\n'.repeat(20000)).length, 40000);
  assert.ok(Date.now() - started < 2000);
  assert.equal(blocks[6].text, '<b>raw</b>');
  // Markup in a file is only ever text.
  assert.deepEqual(blocks[7].spans, [{ t: 'text', text: '<script>alert(1)</script>' }]);
  // A link that is not a web or mail address stays as written.
  assert.deepEqual(markdownSpans('[x](javascript:alert(1))').some((s) => s.t === 'link'), false);
  assert.deepEqual(markdownSpans('snake_case_name'), [{ t: 'text', text: 'snake_case_name' }]);
});

test('columnStats summarises what is on the page', () => {
  const s = columnStats(cols, rows);
  assert.deepEqual(s.columns.map((c) => c.name), ['column', 'type', 'values', 'empty', 'distinct', 'min', 'max', 'mean']);
  assert.deepEqual(s.rows[0], ['region', undefined, 2, 1, 2, 'north', 'south', null]);
  // Numbers compare as numbers, also when a decimal arrived as text.
  assert.deepEqual(s.rows[2], ['amount', undefined, 2, 1, 2, '7', '10.50', 8.75]);
  // Integers past 2^53 arrive as text and must not be rounded to compare them.
  const big = columnStats([cols[2]], [['9007199254740993'], ['9007199254740992'], [5]]);
  assert.deepEqual(big.rows[0].slice(5, 7), ['5', '9007199254740993']);
  assert.ok(compareNumbers('-1.50', '-1.5') === 0 && compareNumbers('-2', '1') < 0 && compareNumbers('-10', '-9') < 0);
  assert.ok(compareNumbers('0.10', '0.9') < 0 && compareNumbers('12', '9.99') > 0 && compareNumbers('-0', 0) === 0);
});

test('keptOutput keeps the first rows and says how many there were', () => {
  const many = Array.from({ length: 450 }, (_, i) => [i]);
  const kept = keptOutput({ columns: [cols[2]], rows: many, truncated: false }, 'printed');
  assert.equal(kept.rows.length, 200);
  assert.equal(kept.total, 450);
  assert.equal(kept.text, 'printed');
  // Saved again without a new run, the original count survives.
  assert.equal(keptOutput({ ...kept }, '').total, 450);
  assert.equal(keptOutput(null, ''), undefined);
});

test('completion finds what is being typed', () => {
  assert.equal(completionAt('SELECT '), null);
  assert.deepEqual(completionAt('SELECT am'), { path: [], prefix: 'am', from: 7 });
  assert.deepEqual(completionAt('FROM main.'), { path: ['main'], prefix: '', from: 10 });
  assert.deepEqual(completionAt('FROM "my cat".sales.or'), { path: ['my cat', 'sales'], prefix: 'or', from: 20 });
  assert.deepEqual(completionAt('FROM main."odd na'), { path: ['main'], prefix: 'odd na', from: 10 });
  assert.deepEqual(completionAt('WHERE o.'), { path: ['o'], prefix: '', from: 8 });
  // A quoted name that is finished is not the start of another.
  assert.deepEqual(completionAt('FROM a.b."bets" b WHERE b.st'), { path: ['b'], prefix: 'st', from: 26 });
  assert.deepEqual(completionAt('FROM "a"."b"."be'), { path: ['a', 'b'], prefix: 'be', from: 13 });
  assert.equal(completionAt('FROM "a" '), null);
});

test('tablesIn reads full names and their aliases', () => {
  assert.deepEqual(tablesIn('SELECT * FROM main.sales.orders o JOIN "my cat".s."t x" AS t ON 1=1 WHERE x'), [
    { catalog: 'main', schema: 'sales', table: 'orders', alias: 'o' },
    { catalog: 'my cat', schema: 's', table: 't x', alias: 't' },
  ]);
  // A keyword after the name is not an alias.
  assert.equal(tablesIn('FROM a.b.c WHERE x')[0].alias, 'c');
});

test('completions are ranked', () => {
  const list = [{ text: 'amount', label: 'amount' }, { text: 'tax_amount', label: 'tax_amount' }, { text: 'amount', label: 'amount' }, { text: 'region', label: 'region' }];
  assert.deepEqual(rankCompletions(list, 'AM').map((c) => c.label), ['amount', 'tax_amount']);
  assert.equal(rankCompletions(list, '').length, 3);
});
