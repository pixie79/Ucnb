// Browser test of Python cells with a real Python from uv.
//   UCNB_BIN=target/debug/ucnb node tests/e2e-python.mjs
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright';

if (spawnSync('uv', ['--version']).status !== 0) {
  console.log('e2e-python skipped: uv is not installed');
  process.exit(0);
}
const dir = mkdtempSync(join(tmpdir(), 'ucnb-python-'));
const cfg = join(dir, 'config.toml');
writeFileSync(cfg, `[server]\nport = 0\nnotebook_dir = "${dir}"\n[python]\nenabled = true\n`);
const ucnb = spawn(process.env.UCNB_BIN, ['--config', cfg, '--local'], { stdio: ['ignore', 'pipe', 'inherit'] });
const url = await new Promise((resolve, reject) => {
  let out = '';
  ucnb.stdout.on('data', (c) => { out += c; const m = out.match(/http:\/\/127\.0\.0\.1\S+/); if (m) resolve(m[0]); });
  ucnb.on('exit', (code) => reject(new Error(`ucnb exited early with ${code}`)));
});

try {
  const browser = await chromium.launch({ executablePath: process.env.CHROME || undefined });
  const page = await browser.newPage();
  const problems = [];
  page.on('console', (m) => { if (m.type() === 'error') problems.push(m.text()); });
  page.on('pageerror', (e) => problems.push(String(e)));
  const asked = [];
  let answer = false;
  page.on('dialog', (d) => { asked.push(d.message()); return answer ? d.accept() : d.dismiss(); });
  await page.goto(url);

  await page.getByRole('button', { name: 'Python', exact: true }).click();
  const cell = page.locator('.cell').first();
  await page.keyboard.type('import ucnb; t = ucnb.sql("SELECT 42 AS answer, \'x\' AS tag"); print("rows", t.num_rows); t');

  // Saying no runs nothing.
  await page.keyboard.press('Control+Enter');
  await page.waitForTimeout(500);
  assert.equal(asked.length, 1);
  assert.match(asked[0], /not sandboxed/);
  assert.equal(await cell.locator('pre.printed').count(), 0);

  // Saying yes runs it; the question is not asked again for this notebook.
  answer = true;
  await cell.getByRole('button', { name: '▶ Run' }).click();
  await cell.getByText('1 row').waitFor({ timeout: 120000 });
  assert.equal(await cell.locator('pre.printed').textContent(), 'rows 1\n');
  assert.deepEqual(await cell.locator('tbody td').allTextContents(), ['42', 'x']);
  assert.match((await cell.locator('thead th').allTextContents()).join(' '), /^answer\S* tag\S*$/);

  // A second cell sees the first one's variables; an error shows as an error.
  await page.getByRole('button', { name: 'Python', exact: true }).click();
  const second = page.locator('.cell').nth(1);
  await page.keyboard.type('t.num_columns * 10');
  await page.keyboard.press('Control+Enter');
  await second.locator('pre.printed').waitFor();
  assert.equal(await second.locator('pre.printed').textContent(), '20');
  assert.equal(asked.length, 2, 'asked once more only for the run that was accepted');

  await page.getByRole('button', { name: 'Python', exact: true }).click();
  const third = page.locator('.cell').nth(2);
  await page.keyboard.type('1 / 0');
  await page.keyboard.press('Control+Enter');
  await third.getByRole('alert').waitFor();
  assert.match(await third.getByRole('alert').textContent(), /ZeroDivisionError/);

  // Mixed cells, both ways: a SQL result reaches Python as _sqldf, and a Python table reaches SQL.
  await page.getByRole('button', { name: 'SQL', exact: true }).click();
  const fourth = page.locator('.cell').nth(3);
  await page.keyboard.type('SELECT 6 AS six');
  await page.keyboard.press('Control+Enter');
  await fourth.getByText('1 row').waitFor();
  await page.getByRole('button', { name: 'Python', exact: true }).click();
  const fifth = page.locator('.cell').nth(4);
  await page.keyboard.type('import pyarrow as pa; six = _sqldf.column("six")[0].as_py(); ucnb.table("from_python", pa.table({"answer": [six * 7]})); six');
  await page.keyboard.press('Control+Enter');
  await fifth.locator('pre.printed').waitFor();
  assert.equal(await fifth.locator('pre.printed').textContent(), '6');
  await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
  const sixth = page.locator('.cell').nth(5);
  await page.keyboard.type('SELECT answer FROM from_python');
  await page.keyboard.press('Control+Enter');
  await sixth.getByText('1 row').waitFor();
  assert.deepEqual(await sixth.locator('tbody td').allTextContents(), ['42']);

  assert.deepEqual(problems, []);

  // A reloaded page is a new notebook: it asks again and sees none of the old variables.
  await page.reload();
  await page.getByRole('button', { name: 'Python', exact: true }).click();
  await page.keyboard.type('t');
  await page.keyboard.press('Control+Enter');
  const fresh = page.locator('.cell').first();
  await fresh.getByRole('alert').waitFor();
  assert.match(await fresh.getByRole('alert').textContent(), /NameError/);
  assert.equal(asked.filter((m) => /not sandboxed/.test(m)).length, 3, 'the reloaded page asked for consent again');

  await browser.close();
  console.log('e2e-python ok');
} finally {
  ucnb.kill();
}
