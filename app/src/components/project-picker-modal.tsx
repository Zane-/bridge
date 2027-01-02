import React from 'react';
import { Modal, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { useBridgeStore } from '@/state/bridge-store';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';

import { Icon } from './icon';
import { ProjectIcon } from './project-icon';

export function ProjectPickerModal({
  visible,
  onClose,
}: {
  visible: boolean;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const insets = useSafeAreaInsets();
  const { projects, activeProjectSlug, selectProject } = useBridgeStore();

  return (
    <Modal visible={visible} transparent animationType="fade" onRequestClose={onClose}>
      <View
        style={{
          flex: 1,
          justifyContent: 'flex-end',
          paddingHorizontal: spacing.lg,
          paddingTop: spacing.lg,
          paddingBottom: Math.max(spacing.lg, insets.bottom + spacing.sm),
        }}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Dismiss project picker"
          onPress={onClose}
          style={[StyleSheet.absoluteFill, { backgroundColor: colors.overlay }]}
        />
        <View
          style={{
            position: 'relative',
            zIndex: 1,
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            padding: spacing.lg,
            maxHeight: '72%',
            width: '100%',
            maxWidth: 460,
            alignSelf: 'center',
            gap: spacing.md,
          }}
        >
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
            }}
          >
            <Text style={[typography.title, { color: colors.text }]}>Switch Project</Text>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close project picker"
              onPress={onClose}
              style={{
                width: MIN_TOUCH_TARGET,
                height: MIN_TOUCH_TARGET,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              <Icon name="close" size={20} color={colors.textSecondary} />
            </Pressable>
          </View>

          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={{ gap: spacing.xs }}
          >
            {projects.length === 0 ? (
              <Text style={[typography.subhead, { color: colors.textMuted, paddingVertical: spacing.lg }]}>
                No projects configured yet.
              </Text>
            ) : (
              projects.map((proj) => {
                const selected = proj.slug === activeProjectSlug;
                return (
                  <Pressable
                    key={proj.slug}
                    accessibilityRole="button"
                    accessibilityLabel={proj.name}
                    accessibilityState={{ selected }}
                    onPress={() => {
                      onClose();
                      if (!selected) {
                        void selectProject(proj.slug);
                      }
                    }}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      minHeight: 54,
                      paddingHorizontal: spacing.md,
                      paddingVertical: spacing.sm,
                      borderRadius: radius.md,
                      borderCurve: 'continuous',
                      backgroundColor: selected ? colors.accentSoft : colors.surfaceRaised,
                      borderWidth: 1,
                      borderColor: selected ? colors.accentBorder : colors.borderSubtle,
                      opacity: pressed ? 0.78 : 1,
                      gap: spacing.sm + 2,
                    })}
                  >
                    <ProjectIcon slug={proj.slug} name={proj.name} size={34} />
                    <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                      <Text
                        numberOfLines={1}
                        style={[typography.headline, { color: colors.text }]}
                      >
                        {proj.name}
                      </Text>
                      <Text
                        numberOfLines={1}
                        style={[typography.caption, { color: colors.textMuted }]}
                      >
                        {proj.repo || proj.slug}
                      </Text>
                    </View>
                    {selected ? <Icon name="check" size={18} color={colors.accent} /> : null}
                  </Pressable>
                );
              })
            )}
          </ScrollView>
        </View>
      </View>
    </Modal>
  );
}
