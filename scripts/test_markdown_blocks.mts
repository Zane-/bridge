import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';

// A parser that stops advancing blocks the event loop, so no in-process timeout can catch it.
// Parse in a child process with a time and memory limit, and announce each input first so a
// failure names the one that hung.
const CHILD = `
import { readFileSync, writeSync } from 'node:fs';
import { registerHooks } from 'node:module';
const src = ${JSON.stringify(new URL('../app/src/', import.meta.url).href)};
registerHooks({
  resolve: (id, context, next) =>
    next(id.startsWith('@/') ? src + id.slice(2) + '.ts' : id, context),
});
const { parseFoldedPreviewBlocks, parseMarkdownBlocks } = await import(src + 'lib/format.ts');
const docs = JSON.parse(readFileSync(0, 'utf8'));
const results = docs.map((doc, index) => {
  writeSync(2, '\\n@' + index + '\\n');
  parseFoldedPreviewBlocks(doc);
  return parseMarkdownBlocks(doc);
});
writeSync(2, '\\n@done\\n');
process.stdout.write(JSON.stringify(results));
`;

type Run = { kind: string; text?: string };
type Block = { kind: string; runs?: Run[]; url?: string };

function parseAll(docs: string[]): Block[][] {
  const child = spawnSync(
    process.execPath,
    ['--no-warnings', '--max-old-space-size=256', '--input-type=module', '--eval', CHILD],
    {
      input: JSON.stringify(docs),
      encoding: 'utf8',
      timeout: 20_000,
      killSignal: 'SIGKILL',
      maxBuffer: 64 * 1024 * 1024,
    },
  );
  if (child.status !== 0) {
    const last = [...child.stderr.matchAll(/^@(\d+)$/gm)].at(-1);
    assert.fail(
      last
        ? `parser did not finish on ${JSON.stringify(docs[Number(last[1])])}`
        : `parser did not start: ${child.stderr}`,
    );
  }
  return JSON.parse(child.stdout) as Block[][];
}

const text = (block: Block) => (block.runs ?? []).map((run) => run.text ?? '').join('');

test('an image with a rejected URL on its own line is shown as text', () => {
  const urls = ['foo.png', './a/foo.png', 'data:image/png;base64,AAAA', 'file:///tmp/foo.png'];
  const docs = urls.map((url) => `![shot](${url})`);
  parseAll(docs).forEach((blocks, index) => {
    assert.deepEqual(blocks.map((block) => block.kind), ['paragraph']);
    assert.equal(text(blocks[0]!), docs[index]);
  });
});

test('a rejected image does not swallow the blocks around it', () => {
  const [blocks] = parseAll(['before\n![shot](foo.png)\n# Title\n- one\n\nafter']);
  assert.deepEqual(
    blocks!.map((block) => block.kind),
    ['paragraph', 'paragraph', 'heading', 'list', 'paragraph'],
  );
});

test('an image with an accepted URL is still an image block', () => {
  const [web, upload] = parseAll([
    '![shot](https://example.com/foo.png)',
    '![shot](/api/attachments/12345678-abcd)',
  ]);
  assert.deepEqual(web, [{ kind: 'image', alt: 'shot', url: 'https://example.com/foo.png' }]);
  assert.deepEqual(upload, [{ kind: 'image', alt: 'shot', url: '/api/attachments/12345678-abcd' }]);
});

test('a heading that contains a line break other than \\n finishes and keeps its text', () => {
  const docs = ['\r', '\u2028', '\u2029'].map((lineBreak) => `# one${lineBreak}two`);
  parseAll(docs).forEach((blocks, index) => {
    assert.equal(blocks.map(text).join(''), docs[index]);
  });
});

test('every sequence of up to three block markers finishes', () => {
  const lines = [
    '', 'text', '#', '# ', '# h', '#### h', '# a\rb', '-', '- ', '- x', '1. x', '>', '> q',
    '```', '```ts', '|', 'a|b', '|-|', '---', '![a](b)', '![a](https://x.y/z)', '![a]()',
    '![a](b) c', '- \u2028', '# \u2028a\u2029b', '\u00a0',
  ];
  const docs = lines.flatMap((a) => [
    a,
    ...lines.flatMap((b) => [`${a}\n${b}`, ...lines.map((c) => `${a}\n${b}\n${c}`)]),
  ]);
  const results = parseAll(docs);
  assert.equal(results.length, docs.length);
  // Each block consumes at least one line, so there can never be more blocks than lines.
  results.forEach((blocks, index) => {
    assert.ok(blocks.length <= docs[index]!.split('\n').length, JSON.stringify(docs[index]));
  });
});

test('a long unclosed app link is parsed quickly', () => {
  // Takes cubic time if the link's path, query and fragment patterns can match the same text.
  const doc = `[a](/item/${'?#'.repeat(8_000)}`;
  const [blocks] = parseAll([doc]);
  assert.equal(blocks!.map(text).join(''), doc);
});

test('app links keep their path, query and fragment', () => {
  const urls = ['/item/12345678', '/item/12345678?a=1#b', '/item/12345678#a?b#c'];
  parseAll(urls.map((url) => `see [a](${url}) now`)).forEach((blocks, index) => {
    assert.deepEqual(
      blocks[0]!.runs!.map((run) => run.kind),
      ['text', 'bridge_link', 'text'],
      urls[index],
    );
  });
});
