import assert from 'node:assert/strict';
import * as nodeModule from 'node:module';
import test from 'node:test';

import {
  buildDictationContext,
  disambiguateTranscript,
  type DictationContextHints,
} from '../app/src/lib/dictation-context.ts';

function sampleContext(): DictationContextHints {
  return buildDictationContext({
    projectSlug: 'acme/web-hub',
    projectName: 'Web Hub',
    channel: '#engineering',
    draftPrefix: 'Checking `mention-composer.tsx` on feat/live-dictation',
    agents: [
      { agent_id: 'build-mac', display_name: 'Build Mac' },
      { agent_id: 'qa-bot', display_name: 'QA Bot' },
      { agent_id: 'review-runner', display_name: null },
      { agent_id: 'AgentZero', display_name: 'Agent Zero' },
      { agent_id: 'all', display_name: 'Everyone' },
    ],
    recentMessages: [
      {
        sender: 'build-mac',
        body: 'Updated `app/src/lib/dictation-context.ts` and BridgeLiveDictationModule.swift for PR #104.',
      },
      {
        sender: 'qa-bot',
        body: '@review-runner verify useBridgeStore and cargo_clippy in crates/bridge-server/src/routes/dictation.rs (commit 9f8a7b6c5d4e).',
      },
    ],
    extraTerms: ['DictationPolishResponse', 'SFSpeechRecognizer'],
  });
}

test('buildDictationContext extracts live terms, code tokens, aliases, and enforces caps', () => {
  const ctx = sampleContext();

  // Curated core software terms
  for (const term of ['main branch', 'main', 'rebase', 'worktree', 'auto-merge', 'clippy', 'Playwright', 'TypeScript', 'SwiftUI', 'SQL', 'cache', 'sync', 'DAG']) {
    assert.ok(ctx.contextualStrings.includes(term), `expected contextualStrings to include "${term}"`);
  }

  // Live project, channel, agent, and recent message file/identifier extraction
  for (const expected of [
    'acme/web-hub',
    'web-hub',
    'Web Hub',
    'engineering',
    'build-mac',
    '@build-mac',
    'mention-composer.tsx',
    'feat/live-dictation',
    'app/src/lib/dictation-context.ts',
    'dictation-context.ts',
    'BridgeLiveDictationModule.swift',
    'BridgeLiveDictationModule',
    'useBridgeStore',
    'cargo_clippy',
    'dictation.rs',
    'DictationPolishResponse',
    'SFSpeechRecognizer',
  ]) {
    assert.ok(ctx.vocabulary.includes(expected), `expected vocabulary to include "${expected}"`);
  }

  // Noisy commit SHAs are ignored
  assert.ok(!ctx.vocabulary.includes('9f8a7b6c5d4e'));

  // Spoken agent aliases cover hyphenated, display_name, and camelCase agents, excluding stopwords
  assert.equal(ctx.spokenAliases['build mac'], '@build-mac');
  assert.equal(ctx.spokenAliases['build-mac'], '@build-mac');
  assert.equal(ctx.spokenAliases['qa bot'], '@qa-bot');
  assert.equal(ctx.spokenAliases['review runner'], '@review-runner');
  assert.equal(ctx.spokenAliases['agent zero'], '@AgentZero');
  assert.equal(ctx.spokenAliases['all'], undefined);
  assert.equal(ctx.spokenAliases['everyone'], undefined);

  // Custom phrases include core templates + dynamic agent templates
  assert.ok(ctx.customPhrases.includes('the main branch'));
  assert.ok(ctx.customPhrases.includes('merge into main'));
  assert.ok(ctx.customPhrases.includes('push to main'));
  assert.ok(ctx.customPhrases.includes('ask build mac'));
  assert.ok(ctx.contextualStrings.length <= 150);
  assert.ok(ctx.customPhrases.length <= 60);

  // Hard cap + case-insensitive deduplication under heavy load
  const big = buildDictationContext({
    agents: Array.from({ length: 40 }, (_, i) => ({
      agent_id: `worker-node-${i}`,
      display_name: i < 2 ? 'Shared Label' : `Worker Node ${i}`,
    })),
    extraTerms: Array.from({ length: 220 }, (_, i) => `CustomSymbol${i}`).concat(['typescript', 'TYPESCRIPT']),
  });
  assert.ok(big.contextualStrings.length <= 150);
  assert.ok(big.customPhrases.length <= 60);
  const lowerCtx = big.contextualStrings.map((s) => s.toLowerCase());
  assert.equal(new Set(lowerCtx).size, lowerCtx.length, 'contextualStrings must be deduplicated');
  // Colliding display_name across two distinct agents is not mapped ambiguously
  assert.equal(big.spokenAliases['shared label'], undefined);
});

test('disambiguateTranscript fixes Maine -> main in git/engineering context without harming normal English', () => {
  const ctx = sampleContext();

  // Engineering contexts
  assert.equal(
    disambiguateTranscript('talking about the Maine branch', { context: ctx }),
    'talking about the main branch',
  );
  assert.equal(disambiguateTranscript('check the Maine branch', { context: ctx }), 'check the main branch');
  assert.equal(disambiguateTranscript('on Maine', { context: ctx }), 'on main');
  assert.equal(disambiguateTranscript('push to Maine', { context: ctx }), 'push to main');
  assert.equal(disambiguateTranscript('merge into Maine', { context: ctx }), 'merge into main');
  assert.equal(disambiguateTranscript('rebase onto Maine', { context: ctx }), 'rebase onto main');
  assert.equal(disambiguateTranscript('head of Maine', { context: ctx }), 'head of main');
  assert.equal(disambiguateTranscript('check Maine CI', { context: ctx }), 'check main CI');
  assert.equal(disambiguateTranscript('Maine branch is green', { context: ctx }), 'Main branch is green');
  assert.equal(disambiguateTranscript('Maine CI is failing', { context: ctx }), 'Main CI is failing');
  assert.equal(disambiguateTranscript('MAINE branch', { context: ctx }), 'MAIN branch');
  assert.equal(disambiguateTranscript('mane branch', { context: ctx }), 'main branch');

  // Cross-boundary context from draftPrefix
  assert.equal(
    disambiguateTranscript('Maine', { context: ctx, draftPrefix: 'please merge into' }),
    'main',
  );
  assert.equal(
    disambiguateTranscript('Maine branch', { context: ctx, draftPrefix: 'check the' }),
    'main branch',
  );

  // Geographic / normal English MUST remain untouched
  assert.equal(disambiguateTranscript('visiting Portland, Maine', { context: ctx }), 'visiting Portland, Maine');
  assert.equal(
    disambiguateTranscript('driving to Maine for vacation', { context: ctx }),
    'driving to Maine for vacation',
  );
  assert.equal(
    disambiguateTranscript('a company based in Maine', { context: ctx }),
    'a company based in Maine',
  );
  assert.equal(
    disambiguateTranscript('walking on Maine Street', { context: ctx }),
    'walking on Maine Street',
  );
  assert.equal(
    disambiguateTranscript('our Maine Coon cat', { context: ctx }),
    'our Maine Coon cat',
  );
  assert.equal(
    disambiguateTranscript("vacation on Maine's coast", { context: ctx }),
    "vacation on Maine's coast",
  );
});

test('disambiguateTranscript handles cache, SQL, sync, DAG, and compound engineering homophones safely', () => {
  const ctx = sampleContext();

  // cash -> cache vs money
  assert.equal(disambiguateTranscript('clear the cash and rebuild', { context: ctx }), 'clear the cache and rebuild');
  assert.equal(disambiguateTranscript('stale redis cash miss', { context: ctx }), 'stale redis cache miss');
  assert.equal(disambiguateTranscript('cashed response layer', { context: ctx }), 'cached response layer');
  assert.equal(disambiguateTranscript('pay with cash at lunch', { context: ctx }), 'pay with cash at lunch');
  assert.equal(disambiguateTranscript('cash flow and cash back', { context: ctx }), 'cash flow and cash back');
  assert.equal(disambiguateTranscript('cash out now', { context: ctx }), 'cash out now');

  // sequel -> SQL / SQLite vs movies/books
  assert.equal(disambiguateTranscript('optimize the sequel query', { context: ctx }), 'optimize the SQL query');
  assert.equal(disambiguateTranscript('run the sequel lite migration', { context: ctx }), 'run the SQLite migration');
  assert.equal(
    disambiguateTranscript('watched the movie sequel last night', { context: ctx }),
    'watched the movie sequel last night',
  );

  // sink -> sync / async vs plumbing/nautical/heatsink
  assert.equal(disambiguateTranscript('keep the branches in sink', { context: ctx }), 'keep the branches in sync');
  assert.equal(disambiguateTranscript('state is out of sink', { context: ctx }), 'state is out of sync');
  assert.equal(disambiguateTranscript('sink with main after rebase', { context: ctx }), 'sync with main after rebase');
  assert.equal(disambiguateTranscript('write a sink function', { context: ctx }), 'write async function');
  assert.equal(
    disambiguateTranscript('put the dishes in the kitchen sink', { context: ctx }),
    'put the dishes in the kitchen sink',
  );
  assert.equal(disambiguateTranscript('check the CPU heat sink', { context: ctx }), 'check the CPU heat sink');

  // deck -> DAG vs presentations/cards
  assert.equal(disambiguateTranscript('inspect the task deck', { context: ctx }), 'inspect the task DAG');
  assert.equal(disambiguateTranscript('dependency deck cycle', { context: ctx }), 'dependency DAG cycle');
  assert.equal(disambiguateTranscript('update the slide deck', { context: ctx }), 'update the slide deck');
  assert.equal(disambiguateTranscript('all hands on deck', { context: ctx }), 'all hands on deck');

  // Compound engineering forms & PR safety
  assert.equal(
    disambiguateTranscript('re base the work tree and enable auto merge', { context: ctx }),
    'rebase the worktree and enable auto-merge',
  );
  assert.equal(
    disambiguateTranscript('cherry pick this commit and run cargo Clippy', { context: ctx }),
    'cherry-pick this commit and run cargo clippy',
  );
  assert.equal(
    disambiguateTranscript('run pie test and play right on type script and swift ui', { context: ctx }),
    'run pytest and Playwright on TypeScript and SwiftUI',
  );
  assert.equal(
    disambiguateTranscript('open a pull request for pr #48', { context: ctx }),
    'open a pull request for PR #48',
  );
  assert.equal(
    disambiguateTranscript('open a pool request on local host', { context: ctx }),
    'open a pull request on localhost',
  );
  assert.equal(
    disambiguateTranscript('coordinate with the PR team', { context: ctx }),
    'coordinate with the PR team',
  );
});

test('disambiguateTranscript promotes N-best Web alternatives and iOS segments without corrupting normal English', () => {
  const ctx = sampleContext();

  // Web N-best promotion for homophone + live file symbol
  assert.equal(
    disambiguateTranscript('check the Maine branch', {
      context: ctx,
      alternatives: ['check the Maine branch', 'check the main branch', 'check the mane branch'],
    }),
    'check the main branch',
  );
  assert.equal(
    disambiguateTranscript('open dictation context', {
      context: ctx,
      alternatives: ['open dictation context', 'open dictation-context.ts'],
    }),
    'open dictation-context.ts',
  );

  // Web N-best MUST NOT override geographic Maine with main
  assert.equal(
    disambiguateTranscript('visiting Portland, Maine', {
      context: ctx,
      alternatives: ['visiting Portland, Maine', 'visiting Portland, main'],
    }),
    'visiting Portland, Maine',
  );

  // Web N-best ignores wildly truncated/divergent alternatives
  assert.equal(
    disambiguateTranscript('we had lunch downtown near the park today', {
      context: ctx,
      alternatives: ['we had lunch downtown near the park today', 'TypeScript'],
    }),
    'we had lunch downtown near the park today',
  );

  // iOS segment-level N-best promotion (homophone + distinctive context symbol)
  assert.equal(
    disambiguateTranscript('Check the Maine branch and inspect dictation', {
      context: ctx,
      segments: [
        { substring: 'Maine', alternatives: ['main', 'mane'], confidence: 0.61 },
        { substring: 'dictation', alternatives: ['dictation-context.ts'], confidence: 0.54 },
      ],
    }),
    'Check the main branch and inspect dictation-context.ts',
  );

  // iOS segment-level non-duplication guard prevents replacing "bridge" -> "useBridgeStore" before "store"
  assert.equal(
    disambiguateTranscript('inspect bridge store', {
      context: ctx,
      segments: [{ substring: 'bridge', alternatives: ['useBridgeStore'], confidence: 0.54 }],
    }),
    'inspect bridge store',
  );

  // iOS segment-level guard preserves geographic Maine
  assert.equal(
    disambiguateTranscript('visiting Portland, Maine', {
      context: ctx,
      segments: [{ substring: 'Maine', alternatives: ['main', 'mane'], confidence: 0.65 }],
    }),
    'visiting Portland, Maine',
  );
});

test('disambiguateTranscript rewrites spoken agent mentions only with explicit cues and stays idempotent', () => {
  const ctx = sampleContext();

  assert.equal(
    disambiguateTranscript('at build mac check CI on Maine', { context: ctx }),
    '@build-mac check CI on main',
  );
  assert.equal(
    disambiguateTranscript('ask build mac to run tests', { context: ctx }),
    'ask @build-mac to run tests',
  );
  assert.equal(
    disambiguateTranscript('tag qa bot and mention review runner.', { context: ctx }),
    'tag @qa-bot and mention @review-runner.',
  );
  assert.equal(
    disambiguateTranscript('ask at build mac about agent zero', { context: ctx }),
    'ask @build-mac about agent zero',
  );
  // DraftPrefix ending with cue verb
  assert.equal(
    disambiguateTranscript('build mac to check it', { context: ctx, draftPrefix: 'please ask' }),
    '@build-mac to check it',
  );
  // Without cue word or with stopwords, leave untouched
  assert.equal(disambiguateTranscript('build mac is online', { context: ctx }), 'build mac is online');
  assert.equal(disambiguateTranscript('not at all', { context: ctx }), 'not at all');

  // Longest-match-first when aliases share a prefix
  const prefixCtx = buildDictationContext({
    agents: [
      { agent_id: 'build', display_name: 'Build' },
      { agent_id: 'build-mac', display_name: 'Build Mac' },
    ],
  });
  assert.equal(disambiguateTranscript('at build mac check CI', { context: prefixCtx }), '@build-mac check CI');

  // Idempotency check across complex input
  const once = disambiguateTranscript(
    'ask build mac to re base the Maine branch, clear the cash, and check usebridgestore over mcp',
    { context: ctx },
  );
  assert.equal(once, 'ask @build-mac to rebase the main branch, clear the cache, and check useBridgeStore over MCP');
  assert.equal(disambiguateTranscript(once, { context: ctx }), once);
});

test('empty, null, and missing context inputs are handled safely', () => {
  const emptyCtx = buildDictationContext({});
  assert.ok(emptyCtx.contextualStrings.length > 0);
  assert.ok(emptyCtx.contextualStrings.length <= 150);
  assert.deepEqual(emptyCtx.spokenAliases, {});

  assert.equal(disambiguateTranscript('', {}), '');
  assert.equal(disambiguateTranscript('   ', { context: null }), '   ');
  assert.equal(disambiguateTranscript('visiting Portland, Maine', { context: null }), 'visiting Portland, Maine');
  assert.equal(
    disambiguateTranscript('talking about the Maine branch', { context: undefined }),
    'talking about the main branch',
  );
});

test('speech-dictation.web wires maxAlternatives, N-best alternatives, and keeps no-options behavior intact', async (t) => {
  const registerHooks = (nodeModule as unknown as {
    registerHooks?: (hooks: {
      resolve: (specifier: string, context: unknown, next: (s: string, c: unknown) => unknown) => unknown;
    }) => void;
  }).registerHooks;
  if (typeof registerHooks !== 'function') {
    t.skip('node:module.registerHooks unavailable on this Node version');
    return;
  }

  registerHooks({
    resolve(specifier, context, next) {
      if (specifier.startsWith('@/')) {
        const rel = specifier.slice(2);
        const mapped = new URL(`../app/src/${rel.endsWith('.ts') ? rel : `${rel}.ts`}`, import.meta.url).href;
        return next(mapped, context);
      }
      return next(specifier, context);
    },
  });

  interface MockResultItem {
    isFinal: boolean;
    length: number;
    [index: number]: { transcript: string };
  }

  const created: MockSpeechRecognition[] = [];
  class MockSpeechRecognition {
    continuous = false;
    interimResults = false;
    maxAlternatives?: number;
    lang = '';
    onstart: (() => void) | null = null;
    onresult: ((ev: { results: MockResultItem[] }) => void) | null = null;
    onerror: ((ev: { error?: string }) => void) | null = null;
    onend: (() => void) | null = null;
    constructor() {
      created.push(this);
    }
    start() {
      this.onstart?.();
    }
    stop() {
      this.onend?.();
    }
    abort() {}
  }

  const makeResult = (transcripts: string[], isFinal: boolean): MockResultItem => {
    const arr = transcripts.map((transcript) => ({ transcript })) as unknown as MockResultItem;
    arr.isFinal = isFinal;
    return arr;
  };

  const prevWindow = (globalThis as Record<string, unknown>).window;
  (globalThis as Record<string, unknown>).window = { SpeechRecognition: MockSpeechRecognition };
  try {
    const { startLiveDictation } = await import('../app/src/lib/speech-dictation.web.ts');

    // 1. Omitting options preserves legacy raw transcript passthrough
    const legacyTranscripts: [string, string][] = [];
    let legacyEnd = '';
    const legacySession = startLiveDictation({
      onListening: () => {},
      onTranscript: (f, i) => legacyTranscripts.push([f, i]),
      onLevel: () => {},
      onEnd: (f) => {
        legacyEnd = f;
      },
      onError: (code) => assert.fail(`unexpected error: ${code}`),
    });
    const rec1 = created[created.length - 1];
    assert.equal(rec1.maxAlternatives, 5);
    rec1.onresult?.({
      results: [makeResult(['talking about the Maine branch', 'talking about the main branch'], false)],
    });
    assert.deepEqual(legacyTranscripts.at(-1), ['', 'talking about the Maine branch']);
    legacySession.stop();
    assert.equal(legacyEnd, 'talking about the Maine branch');

    // 2. Providing options.context + locale + draftPrefix disambiguates live interim/final & onEnd
    const ctx = sampleContext();
    const ctxTranscripts: [string, string][] = [];
    let ctxEnd = '';
    const ctxSession = startLiveDictation(
      {
        onListening: () => {},
        onTranscript: (f, i) => ctxTranscripts.push([f, i]),
        onLevel: () => {},
        onEnd: (f) => {
          ctxEnd = f;
        },
        onError: (code) => assert.fail(`unexpected error: ${code}`),
      },
      { context: ctx, locale: 'en-GB', draftPrefix: 'please merge into' },
    );
    const rec2 = created[created.length - 1];
    assert.equal(rec2.lang, 'en-GB');
    assert.equal(rec2.maxAlternatives, 5);
    rec2.onresult?.({
      results: [
        makeResult(['Maine and ask build mac to clear the cash'], true),
        makeResult(['open dictation context', 'open dictation-context.ts'], false),
      ],
    });
    assert.deepEqual(ctxTranscripts.at(-1), [
      'main and ask @build-mac to clear the cache',
      'open dictation-context.ts',
    ]);
    ctxSession.stop();
    assert.equal(ctxEnd, 'main and ask @build-mac to clear the cache open dictation-context.ts');

    // 3. Geographic sentence remains intact even with options.context + alternative
    let geoEnd = '';
    const geoSession = startLiveDictation(
      {
        onListening: () => {},
        onTranscript: () => {},
        onLevel: () => {},
        onEnd: (f) => {
          geoEnd = f;
        },
        onError: (code) => assert.fail(`unexpected error: ${code}`),
      },
      { context: ctx },
    );
    const rec3 = created[created.length - 1];
    rec3.onresult?.({
      results: [makeResult(['visiting Portland, Maine', 'visiting Portland, main'], true)],
    });
    geoSession.stop();
    assert.equal(geoEnd, 'visiting Portland, Maine');
  } finally {
    if (prevWindow === undefined) {
      delete (globalThis as Record<string, unknown>).window;
    } else {
      (globalThis as Record<string, unknown>).window = prevWindow;
    }
  }
});
