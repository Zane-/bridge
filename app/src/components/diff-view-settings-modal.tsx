import * as Haptics from 'expo-haptics';
import React from 'react';
import { Modal, Platform, Pressable, StyleSheet, Text, View } from 'react-native';

import { Icon } from '@/components/icon';
import {
  countActiveDiffViewOverrides,
  type DiffFontSize,
  type DiffViewPrefs,
} from '@/lib/diff-view-prefs';
import { radius, spacing, typography, useAppTheme } from '@/theme';

export interface DiffViewSettingsModalProps {
  visible: boolean;
  /** Render inside the parent container instead of a full-screen Modal (keeps iOS sheet coordinates aligned). */
  inline?: boolean;
  topOffset: number;
  prefs: DiffViewPrefs;
  defaults: DiffViewPrefs;
  allFilesExpanded: boolean;
  hasFiles: boolean;
  onChangePrefs: (patch: Partial<DiffViewPrefs>) => void;
  onResetDefaults: () => void;
  onExpandAll: () => void;
  onCollapseAll: () => void;
  onClose: () => void;
}

function CompactToggle({ value }: { value: boolean }) {
  const { colors } = useAppTheme();
  return (
    <View
      style={{
        width: 38,
        height: 22,
        borderRadius: 11,
        padding: 2,
        justifyContent: 'center',
        backgroundColor: value ? colors.accent : colors.surfaceMuted,
        borderWidth: 1,
        borderColor: value ? colors.accentBorder : colors.border,
      }}
    >
      <View
        style={{
          width: 16,
          height: 16,
          borderRadius: 8,
          backgroundColor: value ? colors.onAccent : colors.textSecondary,
          alignSelf: value ? 'flex-end' : 'flex-start',
        }}
      />
    </View>
  );
}

function SettingToggleRow({
  label,
  subtitle,
  value,
  onToggle,
}: {
  label: string;
  subtitle: string;
  value: boolean;
  onToggle: () => void;
}) {
  const { colors } = useAppTheme();
  return (
    <Pressable
      accessibilityRole="switch"
      accessibilityState={{ checked: value }}
      onPress={() => {
        if (Platform.OS !== 'web') {
          void Haptics.selectionAsync().catch(() => {});
        }
        onToggle();
      }}
      style={({ pressed }) => ({
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-between',
        gap: spacing.sm,
        paddingHorizontal: spacing.md,
        paddingVertical: 9,
        backgroundColor: pressed ? colors.surfaceRaised : 'transparent',
      })}
    >
      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
        <Text
          numberOfLines={1}
          style={[typography.subhead, { color: colors.text, fontWeight: '600', fontSize: 13.5 }]}
        >
          {label}
        </Text>
        <Text
          numberOfLines={1}
          style={[typography.caption, { color: colors.textMuted, fontSize: 11 }]}
        >
          {subtitle}
        </Text>
      </View>
      <CompactToggle value={value} />
    </Pressable>
  );
}

const FONT_SIZE_OPTIONS: { value: DiffFontSize; label: string }[] = [
  { value: 'sm', label: 'Small' },
  { value: 'md', label: 'Default' },
  { value: 'lg', label: 'Large' },
];

export function DiffViewSettingsModal({
  visible,
  inline = false,
  topOffset,
  prefs,
  defaults,
  allFilesExpanded,
  hasFiles,
  onChangePrefs,
  onResetDefaults,
  onExpandAll,
  onCollapseAll,
  onClose,
}: DiffViewSettingsModalProps) {
  const { colors } = useAppTheme();
  const overrides = countActiveDiffViewOverrides(prefs, defaults);

  if (!visible) return null;

  const overlay = (
    <Pressable
      style={{
        flex: 1,
        backgroundColor: 'rgba(6, 10, 18, 0.35)',
      }}
      onPress={onClose}
    >
      <Pressable
        onPress={(e) => e.stopPropagation()}
        style={{
          position: 'absolute',
          top: topOffset,
          right: spacing.md,
          width: 292,
          maxWidth: '92%',
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          borderCurve: 'continuous',
          borderWidth: 1,
          borderColor: colors.border,
          boxShadow: colors.shadowCard,
          overflow: 'hidden',
        }}
      >
          {/* Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.borderSubtle,
              backgroundColor: colors.surfaceRaised,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
              <Icon name="settings" size={14} color={colors.accent} />
              <Text style={[typography.caption, { color: colors.text, fontWeight: '700', fontSize: 12.5 }]}>
                Diff View Settings
              </Text>
            </View>
            {overrides > 0 ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  if (Platform.OS !== 'web') {
                    void Haptics.selectionAsync().catch(() => {});
                  }
                  onResetDefaults();
                }}
                style={({ pressed }) => ({
                  paddingHorizontal: 8,
                  paddingVertical: 3,
                  borderRadius: radius.full,
                  backgroundColor: colors.accentSoft,
                  borderWidth: 1,
                  borderColor: colors.accentBorder,
                  opacity: pressed ? 0.75 : 1,
                })}
              >
                <Text style={[typography.caption, { color: colors.accent, fontWeight: '700', fontSize: 10.5 }]}>
                  Reset
                </Text>
              </Pressable>
            ) : null}
          </View>

          {/* Toggle switches */}
          <View style={{ paddingVertical: 4 }}>
            <SettingToggleRow
              label="Wrap lines"
              subtitle="Fit code cleanly without horizontal scroll"
              value={prefs.wrapLines}
              onToggle={() => onChangePrefs({ wrapLines: !prefs.wrapLines })}
            />
            <SettingToggleRow
              label="Inline comments"
              subtitle="Show comments & findings inside the diff"
              value={prefs.showInlineComments}
              onToggle={() => onChangePrefs({ showInlineComments: !prefs.showInlineComments })}
            />
            <SettingToggleRow
              label="Line numbers"
              subtitle="Display old & new gutter numbers"
              value={prefs.showLineNumbers}
              onToggle={() => onChangePrefs({ showLineNumbers: !prefs.showLineNumbers })}
            />
            <SettingToggleRow
              label="Changes only"
              subtitle="Hide unchanged context lines"
              value={prefs.changesOnly}
              onToggle={() => onChangePrefs({ changesOnly: !prefs.changesOnly })}
            />
            <SettingToggleRow
              label="Hide generated files"
              subtitle="Filter app/dist, lockfiles, snapshots"
              value={prefs.hideGeneratedFiles}
              onToggle={() => onChangePrefs({ hideGeneratedFiles: !prefs.hideGeneratedFiles })}
            />
          </View>

          {/* Code font size */}
          <View
            style={{
              paddingHorizontal: spacing.md,
              paddingVertical: spacing.sm,
              borderTopWidth: 1,
              borderTopColor: colors.borderSubtle,
              gap: 6,
            }}
          >
            <Text style={[typography.caption, { color: colors.textMuted, fontWeight: '600', fontSize: 11 }]}>
              CODE FONT SIZE
            </Text>
            <View style={{ flexDirection: 'row', gap: 6 }}>
              {FONT_SIZE_OPTIONS.map((opt) => {
                const active = prefs.fontSize === opt.value;
                return (
                  <Pressable
                    key={opt.value}
                    accessibilityRole="radio"
                    accessibilityState={{ selected: active }}
                    onPress={() => {
                      if (Platform.OS !== 'web') {
                        void Haptics.selectionAsync().catch(() => {});
                      }
                      onChangePrefs({ fontSize: opt.value });
                    }}
                    style={({ pressed }) => ({
                      flex: 1,
                      paddingVertical: 6,
                      borderRadius: radius.sm,
                      alignItems: 'center',
                      justifyContent: 'center',
                      backgroundColor: active ? colors.accentSoft : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: active ? colors.accentBorder : colors.border,
                      opacity: pressed ? 0.78 : 1,
                    })}
                  >
                    <Text
                      style={[
                        typography.caption,
                        {
                          color: active ? colors.accent : colors.textSecondary,
                          fontWeight: active ? '700' : '600',
                          fontSize: 12,
                        },
                      ]}
                    >
                      {opt.label}
                    </Text>
                  </Pressable>
                );
              })}
            </View>
          </View>

          {/* Expand / Collapse quick actions */}
          {hasFiles ? (
            <View
              style={{
                flexDirection: 'row',
                gap: spacing.xs,
                paddingHorizontal: spacing.md,
                paddingVertical: spacing.sm,
                borderTopWidth: 1,
                borderTopColor: colors.borderSubtle,
                backgroundColor: colors.surfaceRaised,
              }}
            >
              <Pressable
                accessibilityRole="button"
                onPress={() => {
                  if (Platform.OS !== 'web') {
                    void Haptics.selectionAsync().catch(() => {});
                  }
                  if (allFilesExpanded) {
                    onCollapseAll();
                  } else {
                    onExpandAll();
                  }
                  onClose();
                }}
                style={({ pressed }) => ({
                  flex: 1,
                  flexDirection: 'row',
                  alignItems: 'center',
                  justifyContent: 'center',
                  gap: 6,
                  paddingVertical: 7,
                  borderRadius: radius.sm,
                  backgroundColor: colors.surface,
                  borderWidth: 1,
                  borderColor: colors.border,
                  opacity: pressed ? 0.78 : 1,
                })}
              >
                <Icon
                  name={allFilesExpanded ? 'chevron-up' : 'chevron-down'}
                  size={13}
                  color={colors.textSecondary}
                />
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  {allFilesExpanded ? 'Collapse all files' : 'Expand all files'}
                </Text>
              </Pressable>
            </View>
          ) : null}
        </Pressable>
      </Pressable>
  );

  if (inline) {
    return (
      <View
        style={[
          StyleSheet.absoluteFill,
          {
            zIndex: 1000,
            elevation: 1000,
          },
        ]}
      >
        {overlay}
      </View>
    );
  }

  return (
    <Modal visible transparent animationType="fade" onRequestClose={onClose}>
      {overlay}
    </Modal>
  );
}
