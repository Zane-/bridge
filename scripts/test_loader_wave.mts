import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildLoaderCells,
  computeDiagonalWaveEnergy,
  computeLoaderGeometry,
  resolveLoaderGridCount,
  resolveLoaderPixelSize,
} from '../app/src/lib/loader-wave.ts';

test('resolveLoaderPixelSize and resolveLoaderGridCount map presets and auto-select 3x3 vs 4x4', () => {
  assert.equal(resolveLoaderPixelSize('xs'), 14);
  assert.equal(resolveLoaderPixelSize('small'), 14);
  assert.equal(resolveLoaderPixelSize('sm'), 18);
  assert.equal(resolveLoaderPixelSize('md'), 28);
  assert.equal(resolveLoaderPixelSize('lg'), 44);
  assert.equal(resolveLoaderPixelSize('large'), 44);
  assert.equal(resolveLoaderPixelSize(22), 22);
  assert.equal(resolveLoaderPixelSize(4), 10); // clamps cleanly

  assert.equal(resolveLoaderGridCount(14), 3);
  assert.equal(resolveLoaderGridCount(18), 3);
  assert.equal(resolveLoaderGridCount(20), 3);
  assert.equal(resolveLoaderGridCount(28), 4);
  assert.equal(resolveLoaderGridCount(44), 4);
  assert.equal(resolveLoaderGridCount(44, 3), 3);
});

test('buildLoaderCells creates normalized diagonal coordinates from (0,0) to (n-1,n-1)', () => {
  const cells3 = buildLoaderCells(3);
  assert.equal(cells3.length, 9);
  assert.equal(cells3[0].diagNorm, 0);
  assert.equal(cells3[cells3.length - 1].diagNorm, 1);
  // Anti-diagonal cells share equal diagonal phase
  const topRight = cells3.find((c) => c.row === 0 && c.col === 2);
  const center = cells3.find((c) => c.row === 1 && c.col === 1);
  const bottomLeft = cells3.find((c) => c.row === 2 && c.col === 0);
  assert.equal(topRight?.diagNorm, 0.5);
  assert.equal(center?.diagNorm, 0.5);
  assert.equal(bottomLeft?.diagNorm, 0.5);

  const cells4 = buildLoaderCells(4);
  assert.equal(cells4.length, 16);
  assert.equal(cells4[0].diagNorm, 0);
  assert.equal(cells4[cells4.length - 1].diagNorm, 1);
});

test('computeDiagonalWaveEnergy peaks at wavefront, trails cleanly, and wraps modulo 1', () => {
  // At phase=0.14, diagNorm=0 hits peak energy (~1.0)
  const peakTopLeft = computeDiagonalWaveEnergy(0.14, 0);
  assert.ok(peakTopLeft > 0.99 && peakTopLeft <= 1.0);

  // Bottom-right (diagNorm=1) lags behind top-left by 0.56 phase units
  const peakBottomRight = computeDiagonalWaveEnergy(0.14 + 0.56, 1);
  assert.ok(peakBottomRight > 0.99 && peakBottomRight <= 1.0);

  // Trailing decay decreases monotonically from 0.14 -> 0.62
  const e1 = computeDiagonalWaveEnergy(0.20, 0);
  const e2 = computeDiagonalWaveEnergy(0.40, 0);
  const e3 = computeDiagonalWaveEnergy(0.75, 0);
  assert.ok(e1 > e2 && e2 > e3 && e3 === 0);

  // Modulo wraparound works identically at phase+1
  assert.ok(
    Math.abs(computeDiagonalWaveEnergy(0.35, 0.5) - computeDiagonalWaveEnergy(1.35, 0.5)) < 1e-9,
  );
});

test('computeLoaderGeometry fills the box without overflowing it at every preset size', () => {
  for (const sz of [13, 14, 18, 22, 28, 44]) {
    const grid = resolveLoaderGridCount(sz);
    const geo = computeLoaderGeometry(sz, grid);
    assert.ok(geo.gap >= 1, `gap at ${sz}`);
    assert.ok(geo.cellSize >= 2, `cell size at ${sz}`);
    assert.ok(geo.cellRadius >= 1 && geo.cellRadius < geo.cellSize * 0.5, `radius at ${sz}`);
    // Rounding each cell down to a whole point leaves less than one point per cell unused.
    const total = geo.cellSize * grid + geo.gap * (grid - 1);
    assert.ok(total < sz + 0.02 && total > sz - grid, `${total} drawn in ${sz}`);
  }
});

test('computeLoaderGeometry uses whole points from 18px up, so cells render crisp', () => {
  for (const sz of [18, 22, 28, 44]) {
    const geo = computeLoaderGeometry(sz, resolveLoaderGridCount(sz));
    for (const [name, value] of Object.entries(geo)) {
      assert.ok(Number.isInteger(value), `${name} at ${sz} is ${value}`);
    }
  }
  // The xs preset, which stays below that limit, and the pull-to-refresh loader.
  assert.deepEqual(computeLoaderGeometry(14, 3), { gap: 1, cellSize: 4, cellRadius: 1 });
  assert.deepEqual(computeLoaderGeometry(22, 4), { gap: 2, cellSize: 4, cellRadius: 1 });
});
