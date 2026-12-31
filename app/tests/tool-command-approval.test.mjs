// Run from the repo root: node --test app/tests/*.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildToolCommandDecisionPayload,
  detectToolchainOption,
  extractAttemptedCommandFromDetails,
  extractGranularCommandCandidates,
  validateToolCommandPrefix,
} from '../src/lib/tool-command-approval.ts';

test('extractAttemptedCommandFromDetails extracts the backtick command line', () => {
  const details = `@opus-mac tried to run:\n\`python3 scripts/check-filenames.py\`\n\n• **Allow always (Python)** — enables Python.`;
  assert.equal(
    extractAttemptedCommandFromDetails(details),
    'python3 scripts/check-filenames.py',
  );
  assert.equal(extractAttemptedCommandFromDetails('No command here'), null);
});

test('extractGranularCommandCandidates offers script before blanket binary on legacy python3 card', () => {
  const details = `@opus-mac tried to run:\n\`python3 scripts/check-filenames.py\`\n\n• **Allow always (Python)**`;
  assert.deepEqual(extractGranularCommandCandidates('python3', details), [
    'python3 scripts/check-filenames.py',
    'python3',
  ]);
});

test('extractGranularCommandCandidates supports runner subcommands, python -m, and safe xcrun', () => {
  assert.deepEqual(
    extractGranularCommandCandidates(
      'uv run scripts/check-filenames.py',
      '@bot tried to run:\n`uv run scripts/check-filenames.py --strict`',
    ),
    ['uv run scripts/check-filenames.py', 'uv run', 'uv'],
  );

  assert.deepEqual(
    extractGranularCommandCandidates(
      'python3 -m pytest',
      '@bot tried to run:\n`python3 -m pytest tests/foo.py`',
    ),
    ['python3 -m pytest', 'python3'],
  );

  assert.deepEqual(
    extractGranularCommandCandidates(
      'xcrun simctl list',
      '@bot tried to run:\n`xcrun simctl list devices`',
    ),
    ['xcrun simctl list', 'xcrun simctl'],
  );

  assert.deepEqual(
    extractGranularCommandCandidates('swiftc', '@bot tried to run:\n`swiftc -version`'),
    ['swiftc'],
  );
});

test('validateToolCommandPrefix accepts granular script prefixes and blocks unsafe commands', () => {
  for (const ok of [
    'python3 scripts/check-filenames.py',
    'python3 ./scripts/check-filenames.py',
    'python3 -m pytest',
    'npm run test:unit',
    'uv run scripts/check.py',
    'scripts/check.py',
    'xcrun simctl list',
    'just',
  ]) {
    assert.equal(validateToolCommandPrefix(ok), null, `expected ${ok} to be valid`);
  }

  for (const bad of [
    '',
    'bash',
    'bash scripts/check.sh',
    'python3 && rm -rf /',
    'python3 ../evil.py',
    'python3 /tmp/evil.py',
    'python3 .env',
    'python3 -c',
    'python3 -m',
    'node -e',
    'xcrun',
    'xcrun bash',
    'a b c d e',
  ]) {
    assert.notEqual(validateToolCommandPrefix(bad), null, `expected ${bad} to be rejected`);
  }
});

test('detectToolchainOption identifies Allow always (<Toolchain>) choices', () => {
  const specs = [
    { label: 'Allow always: python3 scripts/check-filenames.py', approves: true },
    { label: 'Allow always (Python)', approves: true },
    { label: 'Allow once', approves: true },
    { label: 'Deny', approves: false },
  ];
  const detected = detectToolchainOption(specs);
  assert.deepEqual(detected, {
    label: 'Allow always (Python)',
    toolchainName: 'Python',
    commandsPreview: 'python3 · pytest · uv',
  });
});

test('buildToolCommandDecisionPayload handles granular new cards, legacy overrides, toolchain, once, and deny', () => {
  const newCardSpecs = [
    { label: 'Allow always: python3 scripts/check-filenames.py', approves: true },
    { label: 'Allow always (Python)', approves: true },
    { label: 'Allow once', approves: true },
    { label: 'Deny', approves: false },
  ];

  // Exact match on new granular option sends no redundant override.
  assert.deepEqual(
    buildToolCommandDecisionPayload({
      action: 'always',
      scopeMode: 'command',
      commandPrefix: 'python3 scripts/check-filenames.py',
      approval: { target: 'python3 scripts/check-filenames.py' },
      optionSpecs: newCardSpecs,
    }),
    {
      decision: 'Allow always: python3 scripts/check-filenames.py',
      note: undefined,
    },
  );

  // Toolchain mode selects the toolchain preset option.
  assert.deepEqual(
    buildToolCommandDecisionPayload({
      action: 'always',
      scopeMode: 'toolchain',
      commandPrefix: 'python3 scripts/check-filenames.py',
      approval: { target: 'python3 scripts/check-filenames.py' },
      optionSpecs: newCardSpecs,
    }),
    {
      decision: 'Allow always (Python)',
      note: undefined,
    },
  );

  // Legacy card (`target = "python3"`, only `Allow always (Python)`) sends `allowed_command`
  // so only the script is added to `allowed_commands` without enabling Python toolchain!
  const legacySpecs = [
    { label: 'Allow always (Python)', approves: true },
    { label: 'Allow once', approves: true },
    { label: 'Deny', approves: false },
  ];
  assert.deepEqual(
    buildToolCommandDecisionPayload({
      action: 'always',
      scopeMode: 'command',
      commandPrefix: 'python3 scripts/check-filenames.py',
      approval: { target: 'python3' },
      optionSpecs: legacySpecs,
      note: 'script only',
    }),
    {
      decision: 'Allow always (Python)',
      allowed_command: 'python3 scripts/check-filenames.py',
      note: 'script only',
    },
  );

  // Allow once with narrowed command on legacy card sends `allowed_command`.
  assert.deepEqual(
    buildToolCommandDecisionPayload({
      action: 'once',
      scopeMode: 'command',
      commandPrefix: 'python3 scripts/check-filenames.py',
      approval: { target: 'python3' },
      optionSpecs: legacySpecs,
    }),
    {
      decision: 'Allow once',
      allowed_command: 'python3 scripts/check-filenames.py',
      note: undefined,
    },
  );

  // Deny never attaches `allowed_command`.
  assert.deepEqual(
    buildToolCommandDecisionPayload({
      action: 'deny',
      scopeMode: 'command',
      commandPrefix: 'python3 scripts/check-filenames.py',
      approval: { target: 'python3' },
      optionSpecs: legacySpecs,
    }),
    {
      decision: 'Deny',
      note: undefined,
    },
  );
});
