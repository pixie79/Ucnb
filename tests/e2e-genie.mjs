// Browser test of the Genie cell against a stand-in Genie space.
//   UCNB_BIN=target/debug/ucnb node tests/e2e-genie.mjs
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright';

const asked = [];
const mock = createServer((req, res) => {
  let body = '';
  req.on('data', (c) => { body += c; });
  req.on('end', () => {
    const send = (v) => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(v)); };
    const u = req.url;
    if (u.endsWith('/start-conversation') || u.endsWith('/messages')) {
      asked.push(`${u.endsWith('/messages') ? 'follow-up' : 'new'}: ${JSON.parse(body).content}`);
      return send({ conversation_id: 'c1', message_id: `m${asked.length}` });
    }
    if (u.endsWith('/execute-query')) {
      asked.push('rerun');
      return send({ statement_response: { status: { state: 'SUCCEEDED' },
        manifest: { format: 'JSON_ARRAY', schema: { columns: [
          { name: 'sport', type_name: 'STRING', type_text: 'STRING' },
          { name: 'stake', type_name: 'DECIMAL', type_text: 'DECIMAL(12,2)' }] } },
        result: { data_array: [['football', '999.00']] } } });
    }
    if (u.endsWith('/query-result')) {
      const second = u.includes('/m2/');
      return send({ statement_response: {
        manifest: { format: 'JSON_ARRAY', schema: { columns: [
          { name: second ? 'month' : 'sport', type_name: 'STRING', type_text: 'STRING' },
          { name: 'stake', type_name: 'DECIMAL', type_text: 'DECIMAL(12,2)' }] } },
        result: { data_array: second ? [['2026-11', '70.25'], ['2026-12', '130.25']] : [['football', '200.50'], ['tennis', '40.00']] } } });
    }
    if (u.includes('/messages/m')) {
      return send({ status: 'COMPLETED', attachments: [
        { attachment_id: 'a1', query: { query: 'SELECT sport, sum(stake) AS stake FROM main.bets.settled GROUP BY ALL', description: 'Total stake.' } },
        { attachment_id: 'a2', text: { content: 'Here you go.' } }] });
    }
    res.statusCode = 404;
    send({ error_code: 'NOT_FOUND', message: u });
  });
});
await new Promise((r) => mock.listen(0, '127.0.0.1', r));
const dir = mkdtempSync(join(tmpdir(), 'ucnb-genie-'));
const cfg = join(dir, 'config.toml');
writeFileSync(cfg, `[server]\nport = 0\nnotebook_dir = "${dir}"\n[workspace]\nhost = "http://127.0.0.1:${mock.address().port}"\ncatalogs = ["main"]\nprefix = "uc_"\n[genie.sales]\nspace_id = "sp1"\n`);

const ucnb = spawn(process.env.UCNB_BIN, ['--config', cfg, '--token', 'test-token'], { stdio: ['ignore', 'pipe', 'inherit'] });
const url = await new Promise((resolve, reject) => {
  let out = '';
  ucnb.stdout.on('data', (c) => { out += c; const m = out.match(/http:\/\/127\.0\.0\.1\S+/); if (m) resolve(m[0]); });
  ucnb.on('exit', (code) => reject(new Error(`ucnb exited early with ${code}`)));
});

// The same space from the command line: one question, rows on stdout,
// Genie's words and SQL on stderr. No catalogs are attached for this.
const cli = (args, env = {}) => new Promise((resolve) => execFile(process.env.UCNB_BIN, ['--config', cfg, ...args],
  { env: { ...process.env, DATABRICKS_TOKEN: 'test-token', ...env }, encoding: 'utf8', timeout: 60000 },
  (err, stdout, stderr) => resolve({ code: err ? (err.code ?? 1) : 0, stdout, stderr })));
{
  const one = await cli(['genie', 'Stake by sport?', '--workspace', 'default']);
  assert.equal(one.code, 0, one.stderr);
  assert.match(one.stdout, /football \| 200\.50/);
  assert.match(one.stdout, /2 rows/);
  assert.match(one.stderr, /Here you go\./);
  assert.match(one.stderr, /SELECT sport, sum\(stake\) AS stake FROM main\.bets\.settled/);
  assert.doesNotMatch(one.stdout + one.stderr, /test-token|unity_catalog/);
  assert.equal(asked.pop(), 'new: Stake by sport?');

  const csv = join(dir, 'answer.csv');
  const saved = await cli(['genie', 'Stake by sport?', '--space', 'sales', '--out', csv], { UCNB_WORKSPACE: 'default' });
  assert.equal(saved.code, 0, saved.stderr);
  assert.match(readFileSync(csv, 'utf8'), /^sport,stake\nfootball,200\.50?\ntennis,40\.00?\n$/);
  asked.pop();

  for (const [args, why] of [
    [['genie', 'x', '--space', 'nope'], /no Genie space named "nope"/],
    [['genie', 'x', '--workspace', 'uat'], /no Genie space is configured here|no workspace named "uat"/],
    [['genie', '  '], /question is empty/],
    [['sql', 'SELECT 1', '--workspace', 'uat'], /no workspace named "uat"/],
  ]) {
    const bad = await cli(args);
    assert.equal(bad.code, 1, args.join(' '));
    assert.match(bad.stderr, why);
  }
  assert.equal(asked.length, 0, 'a refused command must not reach Genie');
}

try {
  const browser = await chromium.launch({ executablePath: process.env.CHROME || undefined });
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  const problems = [];
  page.on('pageerror', (e) => problems.push(e.message));
  await page.goto(url);
  await page.getByRole('button', { name: 'Ask Genie' }).click();
  const cell = page.locator('.cell').first();
  // Nothing optional may leak into the page as the text "false" or "undefined".
  assert.doesNotMatch(await cell.innerText(), /\b(false|undefined)\b/);
  await cell.getByLabel('Your question for Genie').fill('stake by sport?');
  await cell.getByRole('button', { name: 'Ask Genie' }).click();
  // The answer is loaded locally and shown straight away.
  await cell.getByText('2 rows').waitFor();
  assert.deepEqual(await cell.locator('tbody tr').first().locator('td').allTextContents(), ['football', '200.50']);
  await cell.getByText('Here you go. Total stake.').waitFor();
  await cell.getByText(/^As of /).waitFor();
  await cell.getByText('SQL Genie wrote').click();
  assert.match(await cell.locator('details pre').textContent(), /FROM main\.bets\.settled/);

  // Charting and re-running use the local copy: Genie is not asked again.
  await cell.getByRole('button', { name: 'Chart' }).click();
  await cell.locator('.chart canvas').waitFor();
  await cell.getByRole('button', { name: '▶ Run' }).click();
  await cell.locator('.chart canvas').waitFor();
  assert.deepEqual(asked, ['new: stake by sport?']);

  // Refresh re-runs Genie's SQL on Databricks without asking a new question.
  await cell.getByRole('button', { name: 'Refresh data' }).click();
  await cell.getByRole('button', { name: 'Table' }).click();
  await cell.locator('td', { hasText: '999.00' }).waitFor();
  assert.deepEqual(asked, ['new: stake by sport?', 'rerun']);
  asked.pop();

  // A follow-up continues the conversation and replaces the cached answer.
  await cell.getByLabel('Your question for Genie').fill('now by month');
  await cell.getByRole('button', { name: 'Ask again' }).click();
  await cell.getByRole('button', { name: 'Table' }).click();
  await cell.locator('td', { hasText: '2026-11' }).waitFor();
  assert.deepEqual(asked, ['new: stake by sport?', 'follow-up: now by month']);
  assert.doesNotMatch(await cell.innerText(), /\b(false|undefined)\b/);
  // The Databricks dialogs too (one workspace: no chooser, no stray text).
  page.on('dialog', (d) => d.accept());
  await page.getByRole('button', { name: 'Open from Databricks' }).click();
  assert.doesNotMatch(await page.locator('dialog').innerText(), /\b(false|undefined)\b/);
  await page.getByRole('button', { name: 'Close' }).click();
  await page.locator('#conn').click();
  assert.doesNotMatch(await page.locator('dialog').innerText(), /\b(false|undefined)\b/);
  await page.getByRole('button', { name: 'Close' }).click();
  if (process.env.UCNB_SHOTS) await page.screenshot({ path: `${process.env.UCNB_SHOTS}/genie.png`, fullPage: true });
  assert.deepEqual(problems, []);
  await browser.close();
  console.log('e2e-genie ok');
} finally {
  ucnb.kill();
  mock.close();
}
