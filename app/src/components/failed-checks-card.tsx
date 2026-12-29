import * as Linking from 'expo-linking';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Pressable, ScrollView, Text, View } from 'react-native';

import { BridgeLoader } from '@/components/bridge-loader';
import { CopyIconButton } from '@/components/copy-button';
import { Icon } from '@/components/icon';
import { ApiError } from '@/lib/api';
import { sanitizeHttpUrl } from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { radius, spacing, typography, useAppTheme } from '@/theme';
import type { FailedCheck, ItemChecks } from '@/types/bridge';

/** Height of a log before it scrolls. */
const LOG_MAX_HEIGHT = 260;

function CheckRow({ check, initiallyOpen }: { check: FailedCheck; initiallyOpen: boolean }) {
  const { colors } = useAppTheme();
  const [open, setOpen] = useState(initiallyOpen);
  const scroller = useRef<React.ComponentRef<typeof ScrollView>>(null);
  const url = sanitizeHttpUrl(check.url);

  return (
    <View style={{ gap: spacing.xs, borderTopWidth: 1, borderTopColor: colors.border, paddingTop: spacing.sm }}>
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
        <Icon name="alert" size={13} color={colors.danger} />
        <Text selectable style={[typography.subhead, { color: colors.text, fontWeight: '600', flex: 1 }]}>
          {check.name}
        </Text>
        {url ? (
          <Pressable
            accessibilityRole="link"
            accessibilityLabel={`Open ${check.name} on GitHub`}
            hitSlop={8}
            onPress={() => void Linking.openURL(url)}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>Open</Text>
          </Pressable>
        ) : null}
      </View>

      {check.log_tail ? (
        <>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
            <Pressable
              accessibilityRole="button"
              accessibilityState={{ expanded: open }}
              hitSlop={8}
              onPress={() => setOpen((v) => !v)}
              style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}
            >
              <Icon name={open ? 'chevron-down' : 'chevron-right'} size={12} color={colors.textMuted} />
              <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                {open ? 'Hide log' : 'Show log'}
              </Text>
            </Pressable>
            {open ? <CopyIconButton text={check.log_tail} label="Copy log" /> : null}
          </View>
          {open ? (
            <ScrollView
              ref={scroller}
              nestedScrollEnabled
              // The failure is at the end.
              onContentSizeChange={() => scroller.current?.scrollToEnd({ animated: false })}
              style={{
                maxHeight: LOG_MAX_HEIGHT,
                borderRadius: radius.sm,
                backgroundColor: colors.canvas,
                borderWidth: 1,
                borderColor: colors.border,
              }}
              contentContainerStyle={{ padding: spacing.sm }}
            >
              <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 11 }]}>
                {check.log_tail}
              </Text>
            </ScrollView>
          ) : null}
        </>
      ) : check.log_note ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>{check.log_note}</Text>
      ) : null}
    </View>
  );
}

/** Which GitHub checks failed on a PR, read live, with the end of each log. */
export function FailedChecksCard({ itemId, headSha }: { itemId: string; headSha?: string | null }) {
  const { colors } = useAppTheme();
  const { api } = useBridgeStore();
  const [checks, setChecks] = useState<ItemChecks | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [forbidden, setForbidden] = useState(false);
  const latest = useRef(0);

  const load = useCallback(async () => {
    const request = ++latest.current;
    setLoading(true);
    setError(null);
    setForbidden(false);
    try {
      const next = await api.getItemChecks(itemId);
      if (latest.current === request) setChecks(next);
    } catch (err) {
      if (latest.current === request) {
        // Project viewers can't read CI logs, so they get no card rather than an error.
        if (err instanceof ApiError && err.status === 403) setForbidden(true);
        else setError(err instanceof Error ? err.message : 'Could not read the checks from GitHub.');
      }
    } finally {
      if (latest.current === request) setLoading(false);
    }
  }, [api, itemId]);

  useEffect(() => {
    void load();
  }, [load, headSha]);

  if (forbidden) return null;

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.dangerBorder,
        padding: spacing.md,
        gap: spacing.sm,
      }}
    >
      <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: spacing.sm }}>
        <Text style={[typography.headline, { color: colors.text }]}>Failed GitHub checks</Text>
        {loading ? (
          <BridgeLoader size="xs" color={colors.accent} accessibilityLabel="Reading checks" />
        ) : (
          <Pressable accessibilityRole="button" accessibilityLabel="Read the checks again" hitSlop={10} onPress={() => void load()}>
            <Icon name="refresh" size={15} color={colors.textMuted} />
          </Pressable>
        )}
      </View>

      {error ? (
        <Text selectable style={[typography.caption, { color: colors.danger }]}>
          {error}
        </Text>
      ) : null}
      {checks?.stale ? (
        <Text style={[typography.caption, { color: colors.warning }]}>
          {`These ran on ${checks.head_sha.slice(0, 8)}, which is newer than the head Bridge has.`}
        </Text>
      ) : null}
      {checks && checks.failed.length === 0 ? (
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          GitHub reports no failed checks on the current head.
        </Text>
      ) : null}
      {checks?.failed.map((check, index) => (
        <CheckRow key={`${check.name}-${check.url ?? ''}-${index}`} check={check} initiallyOpen={index === 0} />
      ))}
    </View>
  );
}
