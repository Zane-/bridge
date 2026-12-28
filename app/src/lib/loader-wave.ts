export type BridgeLoaderSize = 'xs' | 'sm' | 'md' | 'lg' | 'small' | 'large' | number;
export type BridgeLoaderGrid = 3 | 4;

export const BRIDGE_LOADER_CYCLE_MS = 1550;
export const BRIDGE_LOADER_REDUCED_CYCLE_MS = 2200;

export interface LoaderMeshCell {
  key: string;
  row: number;
  col: number;
  /** Normalized diagonal coordinate in [0, 1] from top-left (0,0) to bottom-right (n-1,n-1). */
  diagNorm: number;
}

export function resolveLoaderPixelSize(size: BridgeLoaderSize | undefined): number {
  if (typeof size === 'number' && Number.isFinite(size)) {
    return Math.max(10, Math.round(size));
  }
  switch (size) {
    case 'xs':
    case 'small':
      return 14;
    case 'sm':
      return 18;
    case 'lg':
    case 'large':
      return 44;
    case 'md':
    default:
      return 28;
  }
}

export function resolveLoaderGridCount(
  pixelSize: number,
  override?: BridgeLoaderGrid,
): BridgeLoaderGrid {
  if (override === 3 || override === 4) return override;
  return pixelSize <= 20 ? 3 : 4;
}

export function buildLoaderCells(grid: BridgeLoaderGrid): LoaderMeshCell[] {
  const maxDiag = Math.max(1, 2 * (grid - 1));
  const cells: LoaderMeshCell[] = [];
  for (let row = 0; row < grid; row += 1) {
    for (let col = 0; col < grid; col += 1) {
      cells.push({
        key: `${row}-${col}`,
        row,
        col,
        diagNorm: (row + col) / maxDiag,
      });
    }
  }
  return cells;
}

/**
 * Pure reference of the Matrix Wave diagonal ripple envelope:
 * crisp smoothstep rise (`0..0.14`) followed by a silky quadratic decay (`0.14..0.62`).
 */
export function computeDiagonalWaveEnergy(phase: number, diagNorm: number): number {
  const raw = phase - diagNorm * 0.56;
  const d = raw - Math.floor(raw);
  if (d < 0.14) {
    const t = d / 0.14;
    return t * t * (3 - 2 * t);
  }
  if (d < 0.62) {
    const t = (d - 0.14) / 0.48;
    const inv = 1 - t;
    return inv * inv;
  }
  return 0;
}

export function computeLoaderGeometry(pixelSize: number, grid: BridgeLoaderGrid): {
  gap: number;
  cellSize: number;
  cellRadius: number;
} {
  const gap =
    pixelSize <= 15
      ? 1
      : pixelSize <= 24
        ? 2
        : Math.max(2, Math.round(pixelSize * 0.085));
  const rawCell = (pixelSize - gap * (grid - 1)) / grid;
  // Snap cell size and corner radius to whole points so iOS Core Animation renders crisp
  // pixel-aligned cells at 2x/3x Retina without fractional subpixel softening.
  const cellSize = Math.max(
    2,
    pixelSize >= 18 ? Math.floor(rawCell) : Number(rawCell.toFixed(2)),
  );
  const cellRadius = Math.max(1, Math.round(cellSize * 0.25));
  return { gap, cellSize, cellRadius };
}
