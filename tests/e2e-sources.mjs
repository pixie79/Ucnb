// External sources through DuckDB's real httpfs extension, in job mode:
// an HTTPS-style API that needs a bearer token and an S3-compatible store
// that needs signed requests. Needs httpfs (embedded, or downloadable).
//   UCNB_BIN=target/release/ucnb node tests/e2e-sources.mjs
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const seen = [];
const csv = (res, req, text) => {
  res.setHeader('content-type', 'text/csv');
  res.setHeader('content-length', Buffer.byteLength(text));
  res.setHeader('accept-ranges', 'bytes');
  res.end(req.method === 'HEAD' ? undefined : text);
};
const deny = (res, code) => { res.statusCode = code; res.end(); };

// An API that only answers a caller holding the token.
const api = createServer((req, res) => {
  const ok = req.headers.authorization === 'Bearer partner-token';
  seen.push(`api ${req.method} ${req.url} ${ok ? 'authorised' : 'refused'}`);
  if (!ok) return deny(res, 401);
  csv(res, req, 'name,age\nann,30\nbob,40\n');
});
// An S3-compatible store that only answers requests signed with the right key.
const s3 = createServer((req, res) => {
  const ok = (req.headers.authorization || '').startsWith('AWS4-HMAC-SHA256 Credential=AKIDREF/');
  seen.push(`s3 ${req.method} ${req.url.split('?')[0]} ${ok ? 'signed' : 'refused'}`);
  if (!ok) return deny(res, 403);
  if (!req.url.startsWith('/ref-bucket/prices/latest.csv')) return deny(res, 404);
  csv(res, req, 'sport,price\nfootball,5/2\ntennis,-200\n');
});
await Promise.all([api, s3].map((s) => new Promise((r) => s.listen(0, '127.0.0.1', r))));
const [apiUrl, s3Host] = [`http://127.0.0.1:${api.address().port}/`, `127.0.0.1:${s3.address().port}`];

const dir = mkdtempSync(join(tmpdir(), 'ucnb-src-'));
const cfg = join(dir, 'config.toml');
writeFileSync(cfg, `[sources.partner]\nkind = "http"\nscope = "${apiUrl}"\nsecret = "env:PARTNER_TOKEN"\n`
  + `[sources.ref]\nkind = "s3"\nscope = "s3://ref-bucket/prices/"\nregion = "eu-west-2"\nendpoint = "http://${s3Host}"\nsecret = "env:REF_KEYS"\n`);
const secrets = { PARTNER_TOKEN: 'partner-token', REF_KEYS: '{"access_key_id": "AKIDREF", "secret_access_key": "ref-secret-value"}' };
const ucnb = (sql, env = secrets) => {
  const base = { ...process.env, HOME: dir, XDG_CACHE_HOME: process.env.XDG_CACHE_HOME || join(dir, 'cache') };
  // Not spawnSync: the stand-in servers above live in this process and must keep answering.
  return new Promise((resolve) => execFile(process.env.UCNB_BIN, ['--config', cfg, 'sql', sql],
    { env: { ...base, ...env }, encoding: 'utf8', timeout: 60000 },
    (err, stdout, stderr) => resolve({ code: err ? (err.code ?? 1) : 0, out: stdout, all: stdout + stderr })));
};

try {
  // The token reaches the API without ever appearing in the SQL.
  const people = await ucnb(`SELECT count(*) AS n, sum(age) AS total FROM read_csv('${apiUrl}data/people.csv')`);
  assert.equal(people.code, 0, people.all);
  assert.match(people.out, /\| 2 \| 70\s+\|/);
  assert.ok(seen.includes('api GET /data/people.csv authorised'), seen.join('\n'));

  // S3 keys sign the request; a Rust function then parses the prices.
  const prices = await ucnb("SELECT sport, odds_to_decimal(price) AS decimal FROM read_csv('s3://ref-bucket/prices/latest.csv') ORDER BY sport");
  assert.equal(prices.code, 0, prices.all);
  assert.match(prices.out, /football \| 3\.5/);
  assert.match(prices.out, /tennis\s+\| 1\.5/);
  assert.ok(seen.some((s) => s.startsWith('s3 GET /ref-bucket/prices/latest.csv signed')), seen.join('\n'));

  // Outside a source's scope its credential is not sent.
  const before = seen.length;
  const other = await ucnb("SELECT * FROM read_csv('s3://another-bucket/x.csv')");
  assert.notEqual(other.code, 0);
  assert.ok(seen.slice(before).every((s) => !s.includes(' signed')), seen.slice(before).join('\n'));

  // A missing secret stops a job before any query runs, and no run ever prints a credential.
  const missing = await ucnb('SELECT 1', { PARTNER_TOKEN: 'partner-token', REF_KEYS: undefined });
  assert.equal(missing.code, 1);
  assert.match(missing.all, /source ref is not ready/);
  const wrong = await ucnb(`SELECT * FROM read_csv('${apiUrl}data/people.csv')`, { ...secrets, PARTNER_TOKEN: 'wrong-token-value' });
  assert.notEqual(wrong.code, 0);
  for (const run of [people, prices, other, missing, wrong]) {
    assert.doesNotMatch(run.all, /partner-token|ref-secret-value|wrong-token-value/);
  }
  console.log('e2e-sources ok');
} finally {
  api.close();
  s3.close();
}
