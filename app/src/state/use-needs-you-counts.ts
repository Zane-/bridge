import { useMemo } from 'react';

import { countNeedsYou } from '@/lib/needs-you';
import { useBridgeStore } from '@/state/bridge-store';

/** Tab badge counts for what waits on the signed-in viewer. */
export function useNeedsYouCounts(): { activity: number; reviews: number } {
  const {
    activeProject,
    caller,
    items,
    pendingApprovals,
    projectDispatchSettings,
    reviewSummaries,
    sessionRoutes,
  } = useBridgeStore();
  const projectSlug = activeProject?.slug;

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
      }),
    [
      caller,
      items,
      pendingApprovals,
      projectDispatchSettings,
      projectSlug,
      reviewSummaries,
      sessionRoutes,
    ],
  );
}
