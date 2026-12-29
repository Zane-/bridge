import { useMemo } from 'react';

import { countNeedsYou } from '@/lib/needs-you';
import { useBridgeStore } from '@/state/bridge-store';

/** Tab badge counts for what waits on the signed-in viewer. */
export function useNeedsYouCounts(): { activity: number; reviews: number } {
  const {
    activeProject,
    caller,
    dispatchControl,
    items,
    pendingApprovals,
    projectDispatchSettings,
    reviewSummaries,
    sessionRoutes,
  } = useBridgeStore();
  const projectSlug = activeProject?.slug;
  const dispatchPaused = dispatchControl.paused;

  return useMemo(
    () =>
      countNeedsYou({
        caller,
        projectSlug,
        items,
        reviewSummaries,
        pendingApprovals,
        sessionRoutes,
        projectDispatchSettings,
        dispatchPaused,
      }),
    [
      caller,
      dispatchPaused,
      items,
      pendingApprovals,
      projectDispatchSettings,
      projectSlug,
      reviewSummaries,
      sessionRoutes,
    ],
  );
}
