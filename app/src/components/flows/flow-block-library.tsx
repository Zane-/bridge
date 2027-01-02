import React, { useMemo, useState } from 'react';
import { Modal, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeRefreshScrollView } from '@/components/bridge-refresh-scroll-view';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon, type IconName } from '@/components/icon';
import {
  FLOW_CATEGORY_META,
  FLOW_SIDE_EFFECT_META,
} from '@/lib/flows-helpers';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FlowBlockDefinition, FlowBlockKind, FlowCategory, FlowRecord } from '@/types/flows';

export type FlowBlockFilterKey = 'all' | 'trigger' | 'subflows' | FlowCategory;

export const FLOW_BLOCK_FILTER_TABS: readonly { key: FlowBlockFilterKey; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'trigger', label: 'Triggers' },
  { key: 'subflows', label: 'Sub-Flows' },
  { key: 'logic', label: 'Logic' },
  { key: 'github', label: 'Git / GitHub' },
  { key: 'dev', label: 'Dev & Tests' },
  { key: 'bridge', label: 'Bridge' },
  { key: 'agent', label: 'Agents' },
  { key: 'custom', label: 'Custom' },
];

function blockIcon(cat: FlowCategory): IconName {
  switch (cat) {
    case 'core':
      return 'now';
    case 'logic':
      return 'code-branch';
    case 'github':
      return 'code-branch';
    case 'dev':
      return 'terminal';
    case 'bridge':
      return 'layers';
    case 'agent':
      return 'sparkles';
    default:
      return 'flows';
  }
}

export interface FlowBlockLibraryProps {
  blocks: FlowBlockDefinition[];
  /** Existing project Flows surfaced as callable Sub-Flows (`logic.call_flow`). */
  subFlows?: FlowRecord[];
  /** Active Flow ID excluded from callable Sub-Flows to prevent trivial self-recursion. */
  excludeFlowId?: string | null;
  /** Restrict to only `'action'` or `'trigger'` when used as a picker. */
  kindFilter?: FlowBlockKind;
  /** Controlled search query when hosted under a pinned header bar. */
  search?: string;
  /** Controlled category filter when hosted under a pinned header bar. */
  category?: FlowBlockFilterKey;
  /** Hide internal search + category controls when the parent header renders them. */
  hideSearchHeader?: boolean;
  refreshing?: boolean;
  onRefresh?: () => void;
  onInspectBlock: (block: FlowBlockDefinition) => void;
  onSelectBlock?: (block: FlowBlockDefinition) => void;
  onSelectSubFlow?: (flow: FlowRecord) => void;
  onCrystallizeBlock?: (block: FlowBlockDefinition) => void;
  selectLabel?: string;
  onOpenCreateBlock: () => void;
}

export function FlowBlockLibrary({
  blocks,
  subFlows = [],
  excludeFlowId = null,
  kindFilter,
  search: controlledSearch,
  category: controlledCategory,
  hideSearchHeader = false,
  refreshing = false,
  onRefresh,
  onInspectBlock,
  onSelectBlock,
  onSelectSubFlow,
  onCrystallizeBlock,
  selectLabel = 'Add to Flow',
  onOpenCreateBlock,
}: FlowBlockLibraryProps) {
  const { colors, mode } = useAppTheme();
  const [localSearch, setLocalSearch] = useState('');
  const [localCategory, setLocalCategory] = useState<FlowBlockFilterKey>('all');
  const search = controlledSearch !== undefined ? controlledSearch : localSearch;
  const category = controlledCategory !== undefined ? controlledCategory : localCategory;

  const tabs = useMemo(
    () =>
      FLOW_BLOCK_FILTER_TABS.filter((t) => {
        if (kindFilter === 'action' && t.key === 'trigger') return false;
        if (t.key === 'subflows' && subFlows.length === 0) return false;
        return true;
      }),
    [kindFilter, subFlows.length],
  );

  const filteredSubFlows = useMemo(() => {
    if (category !== 'all' && category !== 'subflows') return [];
    const q = search.trim().toLowerCase();
    return subFlows.filter((f) => {
      if (excludeFlowId && f.id === excludeFlowId) return false;
      if (!q) return true;
      return (
        f.name.toLowerCase().includes(q) ||
        f.id.toLowerCase().includes(q) ||
        f.description.toLowerCase().includes(q)
      );
    });
  }, [subFlows, excludeFlowId, category, search]);

  const filtered = useMemo(() => {
    if (category === 'subflows') return [];
    const q = search.trim().toLowerCase();
    return blocks.filter((b) => {
      if (kindFilter && b.kind !== kindFilter) return false;
      if (category === 'trigger' && b.kind !== 'trigger') return false;
      if (category !== 'all' && category !== 'trigger' && b.category !== category) return false;
      if (!q) return true;
      return (
        b.name.toLowerCase().includes(q) ||
        b.id.toLowerCase().includes(q) ||
        b.description.toLowerCase().includes(q)
      );
    });
  }, [blocks, kindFilter, category, search]);

  const content = (
    <View style={{ gap: spacing.md }}>
      {/* Custom Block Creator Banner */}
      <View
        style={{
          backgroundColor: colors.surface,
          borderRadius: radius.lg,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.accentBorder,
          padding: spacing.md,
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.sm,
        }}
      >
        <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
            YAML + Markdown Block Catalog
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
            Every trigger &amp; action is a typed .md spec. Synthesize custom blocks with an agent or author directly.
          </Text>
        </View>
        <Pressable
          accessibilityRole="button"
          onPress={onOpenCreateBlock}
          style={({ pressed }) => ({
            flexDirection: 'row',
            alignItems: 'center',
            gap: 5,
            minHeight: 34,
            paddingHorizontal: spacing.md,
            borderRadius: radius.full,
            backgroundColor: colors.accent,
            opacity: pressed ? 0.82 : 1,
          })}
        >
          <Icon name="sparkles" size={13} color={colors.onAccent} />
          <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
            Create Block
          </Text>
        </Pressable>
      </View>

      {/* Search + Category Pills (only when standalone, e.g. inside FlowAddBlockModal) */}
      {!hideSearchHeader ? (
        <>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: spacing.xs + 2,
              backgroundColor: colors.canvas,
              borderRadius: radius.full,
              borderWidth: 1,
              borderColor: search.trim() ? colors.accentBorder : colors.border,
              paddingLeft: spacing.md,
              paddingRight: spacing.xs + 2,
              minHeight: 38,
            }}
          >
            <Icon name="search" size={15} color={colors.textMuted} />
            <BridgeTextInput
              value={search}
              onChangeText={setLocalSearch}
              placeholder="Search triggers & actions…"
              placeholderTextColor={colors.textMuted}
              autoCorrect={false}
              autoCapitalize="none"
              returnKeyType="search"
              style={{
                flex: 1,
                alignSelf: 'stretch',
                color: colors.text,
                fontSize: 14,
                paddingVertical: 0,
                minWidth: 0,
              }}
            />
            {search.length > 0 ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel="Clear block search"
                onPress={() => setLocalSearch('')}
                hitSlop={8}
                style={({ pressed }) => ({
                  width: 24,
                  height: 24,
                  borderRadius: radius.full,
                  alignItems: 'center',
                  justifyContent: 'center',
                  backgroundColor: colors.neutralSoft,
                  opacity: pressed ? 0.7 : 1,
                })}
              >
                <Icon name="close" size={12} color={colors.textSecondary} />
              </Pressable>
            ) : null}
          </View>

          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{ gap: 6 }}
          >
            {tabs.map((tab) => {
              const active = category === tab.key;
              return (
                <Pressable
                  key={tab.key}
                  accessibilityRole="button"
                  accessibilityState={{ selected: active }}
                  onPress={() => setLocalCategory(tab.key)}
                  style={({ pressed }) => ({
                    minHeight: 30,
                    paddingHorizontal: spacing.sm + 4,
                    borderRadius: radius.full,
                    alignItems: 'center',
                    justifyContent: 'center',
                    borderWidth: 1,
                    borderColor: active ? colors.accentBorder : colors.border,
                    backgroundColor: active
                      ? colors.accentSoft
                      : pressed
                        ? colors.surfaceRaised
                        : colors.surface,
                  })}
                >
                  <Text
                    style={[
                      typography.caption,
                      {
                        color: active ? colors.accent : colors.textSecondary,
                        fontWeight: active ? '700' : '600',
                      },
                    ]}
                  >
                    {tab.label}
                  </Text>
                </Pressable>
              );
            })}
          </ScrollView>
        </>
      ) : null}

      {/* Callable Sub-Flows Section (inserts `logic.call_flow` with `flow_id` pre-wired) */}
      {filteredSubFlows.length > 0 && onSelectSubFlow ? (
        <View style={{ gap: spacing.xs + 2 }}>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
            <Icon name="flows" size={13} color={colors.accent} />
            <Text style={[typography.sectionTitle, { color: colors.textMuted }]}>
              {`Sub-Flows (${filteredSubFlows.length})`}
            </Text>
          </View>
          <View style={{ gap: spacing.xs + 2 }}>
            {filteredSubFlows.map((sf) => (
              <View
                key={`subflow:${sf.id}`}
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.md,
                  gap: spacing.xs + 2,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
                  <View
                    style={{
                      width: 30,
                      height: 30,
                      borderRadius: 9,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      alignItems: 'center',
                      justifyContent: 'center',
                      flexShrink: 0,
                    }}
                  >
                    <Icon name="flows" size={15} color={colors.accent} />
                  </View>
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {sf.name}
                      </Text>
                      <Badge label="Sub-Flow" tone="accent" />
                    </View>
                    <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11.5 }]}>
                      {`logic.call_flow · ${sf.id}`}
                    </Text>
                  </View>
                </View>
                {sf.description ? (
                  <Text
                    numberOfLines={2}
                    style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}
                  >
                    {sf.description}
                  </Text>
                ) : null}
                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.xs,
                    paddingTop: spacing.xs,
                    borderTopWidth: 1,
                    borderTopColor: colors.borderSubtle,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    testID={`insert-subflow-${sf.id}`}
                    onPress={() => onSelectSubFlow(sf)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 28,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.accentSoft,
                      borderWidth: 1,
                      borderColor: colors.accentBorder,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="plus" size={12} color={colors.accent} />
                    <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                      Call Sub-Flow
                    </Text>
                  </Pressable>
                </View>
              </View>
            ))}
          </View>
        </View>
      ) : null}

      {/* Block Cards */}
      {filtered.length === 0 && filteredSubFlows.length === 0 ? (
        <View
          style={{
            padding: spacing.xl,
            alignItems: 'center',
            gap: spacing.xs,
            backgroundColor: colors.surface,
            borderRadius: radius.md,
            borderWidth: 1,
            borderColor: colors.border,
          }}
        >
          <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
            No blocks match "{search}"
          </Text>
          <Text style={[typography.caption, { color: colors.textMuted }]}>
            Tap "Create Block" above to synthesize a new YAML+MD block.
          </Text>
        </View>
      ) : (
        <View style={{ gap: spacing.sm }}>
          {filtered.map((block) => {
            const se = FLOW_SIDE_EFFECT_META[block.side_effects];
            const catMeta = FLOW_CATEGORY_META[block.category] ?? FLOW_CATEGORY_META.custom;
            const catColor = mode === 'light' ? catMeta.light : catMeta.dark;
            return (
              <View
                key={`${block.kind}:${block.id}`}
                style={{
                  backgroundColor: colors.surface,
                  borderRadius: radius.md,
                  borderCurve: 'continuous',
                  borderWidth: 1,
                  borderColor: colors.border,
                  padding: spacing.md,
                  gap: spacing.xs + 2,
                }}
              >
                <View style={{ flexDirection: 'row', alignItems: 'flex-start', gap: spacing.sm }}>
                  <View
                    style={{
                      width: 30,
                      height: 30,
                      borderRadius: 9,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      alignItems: 'center',
                      justifyContent: 'center',
                      flexShrink: 0,
                    }}
                  >
                    <Icon name={blockIcon(block.category)} size={15} color={catColor} />
                  </View>
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 5 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {block.name}
                      </Text>
                      <Badge
                        label={block.kind}
                        tone={block.kind === 'trigger' ? 'accent' : 'muted'}
                      />
                      {block.crystallized_from ? (
                        <Badge label="Crystallized" tone="success" icon="sparkles" />
                      ) : null}
                    </View>
                    <Text style={[typography.mono, { color: colors.textMuted, fontSize: 11.5 }]}>
                      {`${block.id} · v${block.version || '1.0.0'}`}
                    </Text>
                  </View>
                </View>

                <Text style={[typography.caption, { color: colors.textSecondary, lineHeight: 17 }]}>
                  {block.description}
                </Text>

                <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 5 }}>
                  <Badge label={se.label} tone={se.tone} />
                  <Badge label={`dry: ${block.dry_run?.mode ?? 'execute_readonly'}`} tone="muted" mono />
                </View>

                <View
                  style={{
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: spacing.xs,
                    paddingTop: spacing.xs,
                    borderTopWidth: 1,
                    borderTopColor: colors.borderSubtle,
                  }}
                >
                  <Pressable
                    accessibilityRole="button"
                    onPress={() => onInspectBlock(block)}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 28,
                      paddingHorizontal: spacing.sm + 2,
                      borderRadius: radius.sm,
                      backgroundColor: colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: colors.border,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="file" size={12} color={colors.textSecondary} />
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                      YAML+MD
                    </Text>
                  </Pressable>

                  {onCrystallizeBlock &&
                  block.kind === 'action' &&
                  !block.sealed &&
                  (block.runtime !== 'deterministic' ||
                    Boolean(block.crystallized_from) ||
                    block.category === 'custom' ||
                    block.category === 'agent') ? (
                    <Pressable
                      accessibilityRole="button"
                      testID={`crystallize-block-${block.id}`}
                      onPress={() => onCrystallizeBlock(block)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        minHeight: 28,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        backgroundColor: block.crystallized_from
                          ? colors.successSoft
                          : colors.surfaceRaised,
                        borderWidth: 1,
                        borderColor: block.crystallized_from
                          ? colors.successBorder
                          : colors.border,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon
                        name="sparkles"
                        size={12}
                        color={block.crystallized_from ? colors.success : colors.accent}
                      />
                      <Text
                        style={[
                          typography.caption,
                          {
                            color: block.crystallized_from ? colors.success : colors.text,
                            fontWeight: '600',
                          },
                        ]}
                      >
                        {block.crystallized_from ? 'Crystallized' : 'Crystallize'}
                      </Text>
                    </Pressable>
                  ) : null}

                  {onSelectBlock && block.kind === 'action' ? (
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => onSelectBlock(block)}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 5,
                        minHeight: 28,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        backgroundColor: colors.accentSoft,
                        borderWidth: 1,
                        borderColor: colors.accentBorder,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon name="plus" size={12} color={colors.accent} />
                      <Text style={[typography.caption, { color: colors.accent, fontWeight: '700' }]}>
                        {selectLabel}
                      </Text>
                    </Pressable>
                  ) : null}
                </View>
              </View>
            );
          })}
        </View>
      )}
    </View>
  );

  if (onRefresh) {
    return (
      <BridgeRefreshScrollView
        refreshing={refreshing}
        onRefresh={onRefresh}
        contentContainerStyle={{ padding: spacing.lg, paddingBottom: spacing.xxl }}
      >
        {content}
      </BridgeRefreshScrollView>
    );
  }

  return (
    <ScrollView contentContainerStyle={{ padding: spacing.md, paddingBottom: spacing.xl }}>
      {content}
    </ScrollView>
  );
}

/** Modal wrapper around `FlowBlockLibrary` for inserting an action block at a specific Flow wire/lane. */
export function FlowAddBlockModal({
  visible,
  blocks,
  subFlows = [],
  excludeFlowId = null,
  onClose,
  onSelectBlock,
  onSelectSubFlow,
  onInspectBlock,
  onOpenCreateBlock,
}: {
  visible: boolean;
  blocks: FlowBlockDefinition[];
  subFlows?: FlowRecord[];
  excludeFlowId?: string | null;
  onClose: () => void;
  onSelectBlock: (block: FlowBlockDefinition) => void;
  onSelectSubFlow?: (flow: FlowRecord) => void;
  onInspectBlock: (block: FlowBlockDefinition) => void;
  onOpenCreateBlock: () => void;
}) {
  const { colors } = useAppTheme();

  return (
    <Modal visible={visible} transparent animationType="fade" onRequestClose={onClose}>
      <Pressable
        onPress={onClose}
        style={{
          flex: 1,
          backgroundColor: colors.overlay,
          justifyContent: 'flex-end',
          padding: spacing.md,
        }}
      >
        <Pressable
          onPress={(e) => e.stopPropagation()}
          style={{
            backgroundColor: colors.canvas,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            maxHeight: '85%',
            width: '100%',
            maxWidth: 620,
            alignSelf: 'center',
            overflow: 'hidden',
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              backgroundColor: colors.surface,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8 }}>
              <Icon name="plus" size={16} color={colors.accent} />
              <Text style={[typography.headline, { color: colors.text }]}>Add Action Block</Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close add block modal"
              onPress={onClose}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={18} color={colors.textSecondary} />
            </Pressable>
          </View>

          <FlowBlockLibrary
            blocks={blocks}
            subFlows={subFlows}
            excludeFlowId={excludeFlowId}
            kindFilter="action"
            selectLabel="Insert Block"
            onSelectBlock={onSelectBlock}
            onSelectSubFlow={onSelectSubFlow}
            onInspectBlock={onInspectBlock}
            onOpenCreateBlock={onOpenCreateBlock}
          />
        </Pressable>
      </Pressable>
    </Modal>
  );
}
