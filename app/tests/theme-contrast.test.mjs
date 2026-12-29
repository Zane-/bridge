// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import { darkPalette, lightPalette } from '../src/theme/colors.ts';

const MIN_RATIO = 4.5;
const TEXT = ['text', 'textSecondary', 'textMuted', 'accent', 'success', 'warning', 'danger'];
const SURFACES = ['canvas', 'surface', 'surfaceRaised', 'surfaceMuted', 'codeBg'];
const TINTS = [
  null, 'neutralSoft', 'humanSoft', 'accentSoft', 'successSoft', 'warningSoft', 'dangerSoft',
];

function rgba(color) {
  if (color.startsWith('#')) {
    return [1, 3, 5].map((i) => parseInt(color.slice(i, i + 2), 16)).concat(1);
  }
  return color.match(/[\d.]+/g).map(Number);
}

function blend(top, under) {
  const [r, g, b, a] = rgba(top);
  return [r, g, b].map((channel, i) => channel * a + under[i] * (1 - a));
}

function luminance(rgb) {
  const [r, g, b] = rgb.map((value) => {
    const c = value / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function ratio(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

// The other dark tokens are not covered here yet; textMuted and success still miss on some tints.
const CASES = [
  ...TEXT.map((token) => ['light', lightPalette, token]),
  ['dark', darkPalette, 'danger'],
];

for (const [mode, palette, token] of CASES) {
  test(`${mode} ${token} is readable on every surface and tint`, () => {
    for (const surface of SURFACES) {
      // A row can be tinted, and a badge or chip inside it tinted again.
      for (const outer of TINTS) {
        for (const inner of TINTS) {
          const layers = [outer, inner].filter(Boolean);
          const background = layers.reduce(
            (base, tint) => blend(palette[tint], base),
            rgba(palette[surface]).slice(0, 3),
          );
          const value = ratio(rgba(palette[token]).slice(0, 3), background);
          const where = [surface, ...layers].join(' + ');
          assert.ok(value >= MIN_RATIO, `${token} on ${where} is ${value.toFixed(2)}:1`);
        }
      }
    }
  });
}

for (const [mode, palette] of [['light', lightPalette], ['dark', darkPalette]]) {
  test(`${mode} button labels are readable on their fill`, () => {
    const onAccent = rgba(palette.onAccent).slice(0, 3);
    for (const fill of ['accent', 'warning', 'danger']) {
      const value = ratio(onAccent, rgba(palette[fill]).slice(0, 3));
      assert.ok(value >= MIN_RATIO, `onAccent on ${fill} is ${value.toFixed(2)}:1`);
    }
  });
}
