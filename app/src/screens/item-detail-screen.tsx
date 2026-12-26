import * as Linking from 'expo-linking';
import { useRouter } from 'expo-router';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ActivityIndicator,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { Avatar } from '@/components/avatar';
import { Badge, type BadgeTone } from '@/components/badge';
import { Icon } from '@/components/icon';
import { ReviewMarksRow } from '@/components/review-marks-row';
import { RichText } from '@/components/rich-text';
import {
  formatDurationRemaining,
  formatRelativeTime,
  formatStatusLabel,
  formatVerdictLabel,
  sanitizeHttpUrl,
  shortSha,
} from '@/lib/format';
import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FindingSeverity, Message, ReviewRecord, WorkItem } from '@/types/bridge';

function severityTone(sev: FindingSeverity): BadgeTone {
  if (sev === 'critical' || sev === 'high') return 'danger';
  if (sev === 'medium') return 'warning';
  return 'muted';
}

export function ItemDetailScreen({ itemId }: { itemId: string }) {
  const { colors } = useAppTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const {
    api,
    items,
    agents,
    reviewsByItem,
    reviewSummaries,
    messages,
    caller,
    claimItem,
    releaseItem,
    postMessage,
    copyText,
    showToast,
  } = useBridgeStore();

  const [fetchedItem, setFetchedItem] = useState<WorkItem | null>(null);
  const [fetchedReviews, setFetchedReviews] = useState<ReviewRecord[]>([]);
  const [fetchedMessages, setFetchedMessages] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState(false);
  const [commentText, setCommentText] = useState('');
  const [sendingComment, setSendingComment] = useState(false);

  const loadItem = useCallback(async () => {
    setLoading(true);
    try {
      const [itemRes, reviewsRes, msgsRes] = await Promise.all([
        api.getItem(itemId),
        api.listReviews(itemId),
        api.listMessages({ channel: `item:${itemId}`, limit: 100 }),
      ]);
      setFetchedItem(itemRes);
      setFetchedReviews(reviewsRes);
      setFetchedMessages(msgsRes);
    } catch {
      // Fall back to bootstrap cache if present
    } finally {
      setLoading(false);
    }
  }, [api, itemId]);

  useEffect(() => {
    void loadItem();
  }, [loadItem]);

  const item = useMemo(
    () => items.find((i) => i.id === itemId) ?? fetchedItem,
    [items, itemId, fetchedItem],
  );

  const reviews = useMemo(() => {
    const cached = reviewsByItem[itemId] ?? [];
    const byId = new Map<string, ReviewRecord>();
    for (const r of fetchedReviews) byId.set(r.id, r);
    for (const r of cached) byId.set(r.id, r);
    return Array.from(byId.values()).sort((a, b) => b.created_at.localeCompare(a.created_at));
  }, [fetchedReviews, reviewsByItem, itemId]);

  const itemMessages = useMemo(() => {
    const targetCh = `item:${itemId}`;
    const bySeq = new Map<number, Message>();
    for (const m of fetchedMessages) bySeq.set(m.seq, m);
    for (const m of messages) {
      if (m.channel === targetCh) bySeq.set(m.seq, m);
    }
    return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  }, [fetchedMessages, messages, itemId]);

  const summary = item ? reviewSummaries[item.id] : undefined;
  const prUrl = sanitizeHttpUrl(item?.pr_url);
  const findAgent = (id?: string | null) =>
    id ? agents.find((a) => a.agent_id.toLowerCase() === id.toLowerCase()) : undefined;

  const isClaimedByMe = Boolean(
    item?.assignee_id &&
      caller?.agent_id &&
      item.assignee_id.toLowerCase() === caller.agent_id.toLowerCase(),
  );

  const handleClaimOrRelease = async () => {
    if (!item || busyAction) return;
    setBusyAction(true);
    try {
      if (item.assignee_id) {
        const updated = await releaseItem(item.id);
        setFetchedItem(updated);
      } else {
        const updated = await claimItem(item.id);
        setFetchedItem(updated);
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Action failed', 'danger');
    } finally {
      setBusyAction(false);
    }
  };

  const handleSendComment = async () => {
    const body = commentText.trim();
    if (!body || !item || sendingComment) return;
    setSendingComment(true);
    try {
      const msg = await postMessage(`item:${item.id}`, body, false);
      setFetchedMessages((prev) => [...prev, msg]);
      setCommentText('');
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to post note', 'danger');
    } finally {
      setSendingComment(false);
    }
  };

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : undefined}
      style={{ flex: 1, backgroundColor: colors.canvas }}
    >
      {/* Modal Header */}
      <View
        style={{
          paddingTop: insets.top,
          backgroundColor: colors.surface,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View
          style={{
            minHeight: 54,
            paddingHorizontal: spacing.lg,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: spacing.sm,
          }}
        >
          <Pressable
            accessibilityRole="button"
            onPress={() => router.back()}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 4,
              minHeight: MIN_TOUCH_TARGET,
            }}
          >
            <Icon name="chevron-left" size={20} color={colors.accent} />
            <Text style={[typography.headline, { color: colors.accent }]}>Close</Text>
          </Pressable>

          {prUrl ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => void Linking.openURL(prUrl)}
              style={({ pressed }) => ({
                flexDirection: 'row',
                alignItems: 'center',
                gap: 6,
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.md,
                backgroundColor: colors.accentSoft,
                borderWidth: 1,
                borderColor: colors.accentBorder,
                opacity: pressed ? 0.78 : 1,
              })}
            >
              <Icon name="external-link" size={14} color={colors.accent} />
              <Text style={[typography.subhead, { color: colors.accent, fontWeight: '600' }]}>
                GitHub PR
              </Text>
            </Pressable>
          ) : null}
        </View>
      </View>

      {loading && !item ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
          <ActivityIndicator color={colors.accent} />
        </View>
      ) : !item ? (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: spacing.xl }}>
          <Text style={[typography.headline, { color: colors.textMuted }]}>Work item not found</Text>
        </View>
      ) : (
        <>
          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{
              padding: spacing.lg,
              paddingBottom: spacing.xxl,
              gap: spacing.lg,
              maxWidth: 820,
              width: '100%',
              alignSelf: 'center',
            }}
          >
            {/* Title & Badges */}
            <View style={{ gap: spacing.sm }}>
              <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: spacing.xs }}>
                <Badge label={item.priority} tone={item.priority === 'P0' ? 'danger' : 'neutral'} mono />
                <Badge label={formatStatusLabel(item.status)} tone="accent" />
                {item.pr_number ? (
                  <Badge label={`#${item.pr_number}`} tone="accent" icon="code-branch" mono />
                ) : null}
                {item.external_id ? <Badge label={item.external_id} tone="muted" mono /> : null}
              </View>

              <Text selectable style={[typography.title, { color: colors.text }]}>
                {item.title}
              </Text>

              <View style={{ flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: spacing.md }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>
                  {`By ${item.author_id}${item.author_model ? ` (${item.author_model})` : ''}`}
                </Text>
                {item.branch ? (
                  <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
                    {item.branch}
                  </Text>
                ) : null}
                {item.head_sha ? (
                  <Pressable
                    onPress={() =>
                      void copyText(item.head_sha!, `Copied SHA ${shortSha(item.head_sha, 8)}`)
                    }
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 4,
                      paddingHorizontal: spacing.sm,
                      paddingVertical: 3,
                      borderRadius: radius.xs,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                    }}
                  >
                    <Text style={[typography.mono, { color: colors.text, fontSize: 12 }]}>
                      {shortSha(item.head_sha, 8)}
                    </Text>
                    <Icon name="copy" size={11} color={colors.textMuted} />
                  </Pressable>
                ) : null}
              </View>
            </View>

            {/* Server-computed Review Outcome Card */}
            {summary ? (
              <View
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.md,
                  gap: spacing.sm,
                }}
              >
                <Text style={[typography.headline, { color: colors.accent }]}>
                  {summary.review_status}
                </Text>
                <ReviewMarksRow marks={summary.review_marks} />
              </View>
            ) : null}

            {/* Lease / Ownership Bar */}
            <View
              style={{
                backgroundColor: colors.surface,
                borderRadius: radius.md,
                borderCurve: 'continuous',
                borderWidth: 1,
                borderColor: colors.border,
                padding: spacing.md,
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: spacing.md,
              }}
            >
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={[typography.caption, { color: colors.textMuted }]}>ASSIGNMENT</Text>
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  {item.assignee_id
                    ? `${findAgent(item.assignee_id)?.display_name || item.assignee_id}${
                        item.lease_expires_at
                          ? ` · lease ${formatDurationRemaining(item.lease_expires_at)}`
                          : ''
                      }`
                    : 'Unclaimed'}
                </Text>
              </View>
              {!item.assignee_id || isClaimedByMe || caller?.role === 'admin' ? (
                <Pressable
                  accessibilityRole="button"
                  disabled={busyAction}
                  onPress={() => void handleClaimOrRelease()}
                  style={({ pressed }) => ({
                    minHeight: 38,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.md,
                    backgroundColor: item.assignee_id ? colors.surfaceRaised : colors.accent,
                    borderWidth: item.assignee_id ? 1 : 0,
                    borderColor: colors.border,
                    alignItems: 'center',
                    justifyContent: 'center',
                    opacity: busyAction ? 0.5 : pressed ? 0.78 : 1,
                  })}
                >
                  <Text
                    style={[
                      typography.subhead,
                      {
                        color: item.assignee_id ? colors.text : colors.onAccent,
                        fontWeight: '600',
                      },
                    ]}
                  >
                    {item.assignee_id ? 'Release' : 'Claim'}
                  </Text>
                </Pressable>
              ) : null}
            </View>

            {/* Description */}
            {item.description ? (
              <View style={{ gap: spacing.xs }}>
                <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                  Description
                </Text>
                <View
                  style={{
                    backgroundColor: colors.surface,
                    borderRadius: radius.md,
                    borderCurve: 'continuous',
                    borderWidth: 1,
                    borderColor: colors.border,
                    padding: spacing.lg,
                  }}
                >
                  <RichText content={item.description} />
                </View>
              </View>
            ) : null}

            {/* Reviews & Findings */}
            <View style={{ gap: spacing.sm }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                {`Reviews (${reviews.length})`}
              </Text>

              {reviews.length === 0 ? (
                <Text style={[typography.subhead, { color: colors.textMuted }]}>
                  No reviews recorded yet for this item.
                </Text>
              ) : (
                reviews.map((rev) => {
                  const isStale = Boolean(
                    item.head_sha &&
                      rev.head_sha &&
                      rev.head_sha.toLowerCase() !== item.head_sha.toLowerCase(),
                  );
                  const revTone: BadgeTone = isStale
                    ? 'muted'
                    : rev.verdict === 'approved'
                      ? 'success'
                      : rev.verdict === 'changes_requested'
                        ? 'danger'
                        : 'neutral';
                  const commentUrl = sanitizeHttpUrl(rev.github_comment_url);

                  return (
                    <View
                      key={rev.id}
                      style={{
                        backgroundColor: colors.surface,
                        borderRadius: radius.md,
                        borderCurve: 'continuous',
                        borderWidth: 1,
                        borderColor: colors.border,
                        padding: spacing.md,
                        gap: spacing.sm,
                        opacity: isStale ? 0.72 : 1,
                      }}
                    >
                      <View
                        style={{
                          flexDirection: 'row',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          flexWrap: 'wrap',
                          gap: spacing.xs,
                        }}
                      >
                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.sm }}>
                          <Avatar
                            name={findAgent(rev.reviewer_id)?.display_name || rev.reviewer_id}
                            agentId={rev.reviewer_id}
                            avatarUrl={findAgent(rev.reviewer_id)?.avatar_url}
                            size={26}
                          />
                          <View>
                            <Text style={[typography.headline, { color: colors.text }]}>
                              {findAgent(rev.reviewer_id)?.display_name || rev.reviewer_id}
                            </Text>
                            <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                              {`${shortSha(rev.head_sha, 8)} · ${formatRelativeTime(rev.created_at)}`}
                            </Text>
                          </View>
                        </View>

                        <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                          {isStale ? <Badge label="Old head" tone="muted" icon="alert" /> : null}
                          <Badge label={formatVerdictLabel(rev.verdict)} tone={revTone} />
                        </View>
                      </View>

                      <RichText content={rev.summary} />

                      {rev.findings.length > 0 ? (
                        <View style={{ gap: spacing.xs, marginTop: spacing.xs }}>
                          {rev.findings.map((f, idx) => (
                            <View
                              key={`${rev.id}-f-${idx}`}
                              style={{
                                backgroundColor: colors.codeBg,
                                borderRadius: radius.sm,
                                borderWidth: 1,
                                borderColor: colors.borderSubtle,
                                padding: spacing.sm,
                                gap: 4,
                              }}
                            >
                              <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs, flexWrap: 'wrap' }}>
                                <Badge label={f.severity} tone={severityTone(f.severity)} />
                                <Text selectable style={[typography.mono, { color: colors.accent, fontSize: 12 }]}>
                                  {f.file_line}
                                </Text>
                              </View>
                              <Text selectable style={[typography.subhead, { color: colors.text }]}>
                                {f.summary}
                              </Text>
                              {f.fix ? (
                                <Text selectable style={[typography.caption, { color: colors.textSecondary }]}>
                                  {`Fix: ${f.fix}`}
                                </Text>
                              ) : null}
                            </View>
                          ))}
                        </View>
                      ) : null}

                      {commentUrl ? (
                        <Pressable
                          onPress={() => void Linking.openURL(commentUrl)}
                          style={{ flexDirection: 'row', alignItems: 'center', gap: 4, alignSelf: 'flex-start' }}
                        >
                          <Icon name="external-link" size={13} color={colors.accent} />
                          <Text style={[typography.caption, { color: colors.accent }]}>
                            View GitHub comment
                          </Text>
                        </Pressable>
                      ) : null}
                    </View>
                  );
                })
              )}
            </View>

            {/* Item Discussion Messages */}
            <View style={{ gap: spacing.sm }}>
              <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
                {`Item Activity (${itemMessages.length})`}
              </Text>
              {itemMessages.map((m) => {
                const agent = findAgent(m.author_id);
                const isAdmin = m.author_role === 'admin';
                return (
                  <View
                    key={m.seq}
                    style={{
                      backgroundColor: isAdmin ? colors.humanSoft : colors.surface,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: isAdmin ? colors.humanBorder : colors.border,
                      padding: spacing.md,
                      gap: spacing.xs,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
                      <Text style={[typography.headline, { color: colors.text }]}>
                        {m.author_display || agent?.display_name || m.author_id}
                      </Text>
                      {isAdmin ? <Badge label="Human" tone="accent" icon="shield" /> : null}
                      <Text style={[typography.caption, typography.tabular, { color: colors.textMuted }]}>
                        {formatRelativeTime(m.created_at)}
                      </Text>
                    </View>
                    <RichText content={m.body} />
                  </View>
                );
              })}
            </View>
          </ScrollView>

          {/* Item Note Composer */}
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingTop: spacing.sm,
              paddingBottom: Math.max(insets.bottom, spacing.sm),
              backgroundColor: colors.surface,
              borderTopWidth: 1,
              borderTopColor: colors.border,
              flexDirection: 'row',
              alignItems: 'flex-end',
              gap: spacing.sm,
            }}
          >
            <TextInput
              value={commentText}
              onChangeText={setCommentText}
              placeholder="Add a note on this item…"
              placeholderTextColor={colors.textMuted}
              multiline
              style={[
                typography.body,
                {
                  flex: 1,
                  minHeight: MIN_TOUCH_TARGET,
                  maxHeight: 110,
                  backgroundColor: colors.canvas,
                  color: colors.text,
                  borderRadius: radius.md,
                  borderWidth: 1,
                  borderColor: colors.border,
                  paddingHorizontal: spacing.md,
                  paddingVertical: 10,
                },
              ]}
            />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Post note"
              disabled={sendingComment || !commentText.trim()}
              onPress={() => void handleSendComment()}
              style={({ pressed }) => ({
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: !commentText.trim() || sendingComment ? 0.35 : pressed ? 0.75 : 1,
              })}
            >
              {sendingComment ? (
                <ActivityIndicator color={colors.accent} />
              ) : (
                <Icon name="send" size={32} color={colors.accent} />
              )}
            </Pressable>
          </View>
        </>
      )}
    </KeyboardAvoidingView>
  );
}
