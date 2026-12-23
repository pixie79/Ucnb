import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createRequire } from 'node:module';
import {
  autoChart, buildRequest, chartSpec, cleanChart, formatTime, fqName, fromArrow, isNumericType,
  scaleDecimal,
} from './lib.mjs';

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
