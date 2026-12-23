// External sources through DuckDB's real httpfs extension, in job mode:
// an HTTPS-style API that needs a bearer token and an S3-compatible store
// that needs signed requests. Needs httpfs (embedded, or downloadable).
//   UCNB_BIN=target/release/ucnb node tests/e2e-sources.mjs
import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const seen = [];
const sent = [];
// A zip and a tar, each with a large member that should never be downloaded.
const work = mkdtempSync(join(tmpdir(), 'ucnb-arc-'));
execFileSync('python3', ['-c', `
import os, sys, tarfile, zipfile
d = sys.argv[1]
open(d + '/wanted.csv', 'w').write('sport,price\\nfootball,5/2\\n')
open(d + '/huge.bin', 'wb').write(os.urandom(6 << 20))
with zipfile.ZipFile(d + '/day.zip', 'w', zipfile.ZIP_DEFLATED) as z:
    z.write(d + '/huge.bin', 'huge.bin'); z.write(d + '/wanted.csv', 'in/wanted.csv')
with tarfile.open(d + '/big.tar', 'w') as t:
    t.add(d + '/huge.bin', 'huge.bin'); t.add(d + '/wanted.csv', 'in/wanted.csv')
`, work]);
const archives = { zip: readFileSync(join(work, 'day.zip')), tar: readFileSync(join(work, 'big.tar')) };
// Send a file the way S3 and web servers do, honouring `Range`.
const ranged = (res, req, body) => {
  res.setHeader('accept-ranges', 'bytes');
  const m = /^bytes=(\d+)-(\d+)$/.exec(req.headers.range || '');
  if (!m) { res.setHeader('content-length', body.length); return res.end(body); }
  const [start, end] = [Number(m[1]), Math.min(Number(m[2]), body.length - 1)];
  res.statusCode = 206;
  res.setHeader('content-range', `bytes ${start}-${end}/${body.length}`);
  res.setHeader('content-length', end - start + 1);
  sent.push(end - start + 1);
  return res.end(body.subarray(start, end + 1));
};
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
  if (req.url === '/drop/day.zip') return ranged(res, req, archives.zip);
  csv(res, req, 'name,age\nann,30\nbob,40\n');
});
// An S3-compatible store that only answers requests signed with the right key.
const s3 = createServer((req, res) => {
  const ok = (req.headers.authorization || '').startsWith('AWS4-HMAC-SHA256 Credential=AKIDREF/');
  seen.push(`s3 ${req.method} ${req.url.split('?')[0]} ${ok ? 'signed' : 'refused'}`);
  if (!ok) return deny(res, 403);
  if (req.url === '/ref-bucket/prices/big.tar') return ranged(res, req, archives.tar);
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
const ucnb = (sql, env = secrets, extra = []) => {
  const base = { ...process.env, HOME: dir, XDG_CACHE_HOME: process.env.XDG_CACHE_HOME || join(dir, 'cache') };
  // Not spawnSync: the stand-in servers above live in this process and must keep answering.
  return new Promise((resolve) => execFile(process.env.UCNB_BIN, ['--config', cfg, ...(env.UCNB_WRITE ? ['--write'] : []), 'sql', sql, ...extra],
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

  // One file out of a zip behind the API and out of a tar on S3. Each
  // request carries the source's credential, and the 6 MB member beside
  // the wanted file is not downloaded.
  const downloaded = async (sql) => {
    sent.length = 0;
    const run = await ucnb(sql);
    assert.equal(run.code, 0, run.all);
    return { out: run.out, bytes: sent.reduce((a, b) => a + b, 0) };
  };
  const zipped = await downloaded(`SELECT sport, odds_to_decimal(price) AS d FROM read_csv('zip://${apiUrl}drop/day.zip/in/wanted.csv')`);
  assert.match(zipped.out, /football \| 3\.5/);
  assert.ok(zipped.bytes > 0 && zipped.bytes < archives.zip.length / 2, `zip: ${zipped.bytes} of ${archives.zip.length} bytes`);
  const tarred = await downloaded("SELECT sport FROM read_csv('tar://s3://ref-bucket/prices/big.tar/in/*.csv')");
  assert.match(tarred.out, /football/);
  assert.ok(tarred.bytes > 0 && tarred.bytes < archives.tar.length / 2, `tar: ${tarred.bytes} of ${archives.tar.length} bytes`);
  assert.ok(seen.includes('s3 GET /ref-bucket/prices/big.tar signed') && !seen.includes('s3 GET /ref-bucket/prices/big.tar refused'), seen.join('\n'));
  assert.ok(seen.includes('api GET /drop/day.zip authorised'));
  const listed = await downloaded("SELECT name FROM 'tar://s3://ref-bucket/prices/big.tar' ORDER BY name");
  assert.match(listed.out, /huge\.bin/);
  assert.match(listed.out, /in\/wanted\.csv/);
  // An archive no source covers is not fetched with someone else's credential.
  const stray = await ucnb("SELECT * FROM 'zip://s3://another-bucket/x.zip/a.csv'");
  assert.notEqual(stray.code, 0);
  assert.match(stray.all, /no \[sources\] entry covers/);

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

  // With the allowlist on, SQL reaches the configured sources and nothing else.
  writeFileSync(cfg, `${readFileSync(cfg, 'utf8')}[network]\nmode = "enforce"\n`);
  const still = await ucnb(`SELECT count(*) AS n, sum(age) AS total FROM read_csv('${apiUrl}data/people.csv')`);
  assert.equal(still.code, 0, still.all);
  assert.match(still.out, /\| 2 \| 70\s+\|/);
  const s3Still = await ucnb("SELECT count(*) AS n FROM read_csv('s3://ref-bucket/prices/latest.csv')");
  assert.equal(s3Still.code, 0, s3Still.all);
  const elsewhere = createServer((req, res) => { seen.push(`elsewhere ${req.url}`); res.end('a\n1\n'); });
  await new Promise((r) => elsewhere.listen(0, '127.0.0.1', r));
  const out = join(dir, 'out.csv');
  try {
    const leakTo = `http://127.0.0.1:${elsewhere.address().port}/`;
    for (const [label, sql] of [
      ['another host', `SELECT * FROM read_csv('${leakTo}x.csv')`],
      ['data in a URL', `SELECT * FROM read_csv('${leakTo}' || 'secret-row' || '.csv')`],
      ['another bucket', "SELECT * FROM read_csv('s3://another-bucket/x.csv')"],
      ['a local file', "SELECT * FROM read_csv('/etc/hostname', header = false)"],
      ['an archive on another host', `SELECT * FROM 'zip://${leakTo}x.zip/a.csv'`],
      ['a local archive', "SELECT * FROM 'zip:///etc/x.zip/a.csv'"],
      ['a local write', `COPY (SELECT 1 AS x) TO '${join(dir, 'leak.csv')}'`],
      ['an extension download', 'INSTALL spatial'],
      ['switching it off', 'SET enable_external_access = true'],
      ['widening it', "SET allowed_directories = ['/']"],
    ]) {
      const run = await ucnb(sql, { ...secrets, UCNB_WRITE: '1' });
      assert.notEqual(run.code, 0, `${label} should be refused`);
      assert.match(run.all, /disabled (by|through) configuration|Cannot (enable|change)|outside the network allowlist|cannot find/, `${label}: ${run.all}`);
    }
    assert.ok(seen.every((s) => !s.startsWith('elsewhere')), seen.join('\n'));
    assert.ok(!existsSync(join(dir, 'leak.csv')));
    // Archives from an allowed source still work, through ucnb's private folder.
    const zipOn = await ucnb(`SELECT count(*) AS n FROM read_csv('zip://${apiUrl}drop/day.zip/in/wanted.csv')`);
    assert.equal(zipOn.code, 0, zipOn.all);
    // The one file the job was told to write is still allowed.
    const saved = await ucnb(`SELECT count(*) AS n FROM read_csv('${apiUrl}data/people.csv')`, secrets, ['--out', out]);
    assert.equal(saved.code, 0, saved.all);
    assert.equal(readFileSync(out, 'utf8').trim(), 'n\n2');
  } finally {
    elsewhere.close();
  }
  console.log(`e2e-sources ok (one file from a ${archives.zip.length}-byte zip cost ${zipped.bytes} bytes; from a ${archives.tar.length}-byte tar, ${tarred.bytes})`);
} finally {
  api.close();
  s3.close();
}
