import { requireNativeView } from 'expo';
import React, { useEffect, useMemo, useState } from 'react';
import {
  ActivityIndicator,
  Modal,
  Platform,
  Pressable,
  ScrollView,
  Text,
  View,
  type ViewProps,
} from 'react-native';

import { Icon } from '@/components/icon';
import {
  buildSandboxedHtmlDocument,
  MAX_SANDBOX_HTML_BYTES,
} from '@/lib/sandbox-html';
import { radius, spacing, typography, useAppTheme } from '@/theme';

type NativeSandboxedHtmlProps = {
  html: string;
} & ViewProps;

let NativeSandboxedHtmlView: React.ComponentType<NativeSandboxedHtmlProps> | null = null;
if (Platform.OS === 'ios') {
  try {
    NativeSandboxedHtmlView =
      requireNativeView<NativeSandboxedHtmlProps>('BridgeSandboxedHtml');
  } catch {
    NativeSandboxedHtmlView = null;
  }
}

function SandboxedHtmlSurface({
  html,
  height,
  title,
}: {
  html: string;
  height: number;
  title: string;
}) {
  const { colors, mode } = useAppTheme();
  const wrappedDoc = useMemo(
    () => buildSandboxedHtmlDocument(html, mode === 'dark' ? 'dark' : 'light'),
    [html, mode],
  );

  if (html.length > MAX_SANDBOX_HTML_BYTES) {
    return (
      <View style={{ padding: spacing.md, gap: 6 }}>
        <Text style={[typography.subhead, { color: colors.warning, fontWeight: '600' }]}>
          Mockup exceeds 512 KiB sandbox preview limit
        </Text>
        <Text style={[typography.caption, { color: colors.textMuted }]}>
          Switch to Source view to inspect the HTML safely.
        </Text>
      </View>
    );
  }

  if (Platform.OS === 'web') {
    // STRICT SANDBOX: `sandbox="allow-scripts"` WITHOUT `allow-same-origin`, `allow-popups`,
    // `allow-forms`, or `allow-top-navigation`, plus strict egress-blocking CSP meta tag.
    return React.createElement('iframe', {
      title: `Sandboxed preview: ${title}`,
      sandbox: 'allow-scripts',
      referrerPolicy: 'no-referrer',
      srcDoc: wrappedDoc,
      style: {
        width: '100%',
        height,
        border: 'none',
        display: 'block',
        backgroundColor: 'transparent',
      },
    });
  }

  if (NativeSandboxedHtmlView) {
    return (
      <NativeSandboxedHtmlView
        html={wrappedDoc}
        style={{ width: '100%', height, backgroundColor: 'transparent' }}
      />
    );
  }

  return (
    <View style={{ padding: spacing.md, gap: 6 }}>
      <Text style={[typography.subhead, { color: colors.textSecondary, fontWeight: '600' }]}>
        Native HTML sandbox view requires an updated iOS build
      </Text>
      <Text style={[typography.caption, { color: colors.textMuted }]}>
        Reinstall the iOS app to render interactive HTML mockups natively on iPhone, or tap Source above.
      </Text>
    </View>
  );
}

export function SandboxedHtmlPreview({
  html,
  title = 'HTML Mockup',
  initialHeight = 320,
  onCollapseToCode,
}: {
  html: string;
  title?: string;
  initialHeight?: number;
  onCollapseToCode?: () => void;
}) {
  const { colors } = useAppTheme();
  const [viewMode, setViewMode] = useState<'preview' | 'source'>('preview');
  const [fullscreen, setFullscreen] = useState(false);

  return (
    <View
      style={{
        backgroundColor: colors.surface,
        borderRadius: radius.md,
        borderCurve: 'continuous',
        borderWidth: 1,
        borderColor: colors.accentBorder,
        overflow: 'hidden',
        maxWidth: '100%',
      }}
    >
      {/* Header chrome */}
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: spacing.xs,
          paddingHorizontal: spacing.md,
          paddingVertical: spacing.xs + 2,
          backgroundColor: colors.surfaceRaised,
          borderBottomWidth: 1,
          borderBottomColor: colors.border,
        }}
      >
        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6, flexShrink: 1 }}>
          <Icon name="sparkles" size={13} color={colors.accent} />
          <Text numberOfLines={1} style={[typography.caption, { color: colors.text, fontWeight: '700' }]}>
            {title}
          </Text>
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              gap: 3,
              paddingHorizontal: 6,
              paddingVertical: 2,
              borderRadius: radius.full,
              backgroundColor: colors.accentSoft,
            }}
          >
            <Icon name="shield" size={10} color={colors.accent} />
            <Text style={[typography.caption, { color: colors.accent, fontSize: 10, fontWeight: '700' }]}>
              Sandboxed · Offline
            </Text>
          </View>
        </View>

        <View style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <Pressable
            accessibilityRole="button"
            onPress={() => setViewMode((m) => (m === 'preview' ? 'source' : 'preview'))}
            style={{
              paddingHorizontal: spacing.sm,
              paddingVertical: 3,
              borderRadius: radius.xs,
              backgroundColor: colors.canvas,
              borderWidth: 1,
              borderColor: colors.border,
            }}
          >
            <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
              {viewMode === 'preview' ? 'Source' : 'Preview'}
            </Text>
          </Pressable>
          <Pressable
            accessibilityRole="button"
            onPress={() => setFullscreen(true)}
            style={{
              paddingHorizontal: spacing.sm,
              paddingVertical: 3,
              borderRadius: radius.xs,
              backgroundColor: colors.accentSoft,
              borderWidth: 1,
              borderColor: colors.accentBorder,
            }}
          >
            <Text style={[typography.caption, { color: colors.accent, fontWeight: '600' }]}>
              Expand
            </Text>
          </Pressable>
          {onCollapseToCode ? (
            <Pressable
              accessibilityRole="button"
              onPress={onCollapseToCode}
              style={{ paddingHorizontal: 4, paddingVertical: 3 }}
            >
              <Icon name="close" size={14} color={colors.textMuted} />
            </Pressable>
          ) : null}
        </View>
      </View>

      {viewMode === 'preview' ? (
        <SandboxedHtmlSurface html={html} height={initialHeight} title={title} />
      ) : (
        <ScrollView
          horizontal
          style={{ maxHeight: initialHeight }}
          contentContainerStyle={{ padding: spacing.md }}
        >
          <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
            {html}
          </Text>
        </ScrollView>
      )}

      {/* Fullscreen Sandboxed Modal */}
      {fullscreen ? (
        <Modal
          visible
          animationType="slide"
          onRequestClose={() => setFullscreen(false)}
        >
          <View style={{ flex: 1, backgroundColor: colors.canvas }}>
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                justifyContent: 'space-between',
                paddingHorizontal: spacing.lg,
                paddingTop: Platform.OS === 'ios' ? 54 : spacing.md,
                paddingBottom: spacing.md,
                backgroundColor: colors.surface,
                borderBottomWidth: 1,
                borderBottomColor: colors.border,
                gap: spacing.sm,
              }}
            >
              <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
                <Icon name="shield" size={15} color={colors.accent} />
                <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flexShrink: 1 }]}>
                  {`${title} (Sandboxed · No network)`}
                </Text>
              </View>
              <Pressable
                accessibilityRole="button"
                onPress={() => setFullscreen(false)}
                style={{
                  paddingHorizontal: spacing.md,
                  paddingVertical: 6,
                  borderRadius: radius.md,
                  backgroundColor: colors.surfaceRaised,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                  Close
                </Text>
              </Pressable>
            </View>
            <View style={{ flex: 1 }}>
              <SandboxedHtmlSurface html={html} height={Platform.OS === 'web' ? 760 : 700} title={title} />
            </View>
          </View>
        </Modal>
      ) : null}
    </View>
  );
}

export function SandboxedHtmlAttachmentModal({
  url,
  title,
  authHeaders,
  onClose,
}: {
  url: string;
  title: string;
  authHeaders?: Record<string, string>;
  onClose: () => void;
}) {
  const { colors } = useAppTheme();
  const [html, setHtml] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showSource, setShowSource] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setHtml(null);
    setError(null);
    void fetch(url, {
      credentials: Platform.OS === 'web' ? 'include' : undefined,
      headers: authHeaders,
    })
      .then(async (res) => {
        if (!res.ok) throw new Error(`Failed to fetch mockup (HTTP ${res.status})`);
        const text = await res.text();
        if (text.length > MAX_SANDBOX_HTML_BYTES) {
          throw new Error('Mockup exceeds 512 KiB sandbox preview limit');
        }
        if (!cancelled) setHtml(text);
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : 'Could not load HTML mockup');
        }
      });
    return () => {
      cancelled = true;
    };
  }, [url, authHeaders]);

  return (
    <Modal visible animationType="slide" onRequestClose={onClose}>
      <View style={{ flex: 1, backgroundColor: colors.canvas }}>
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingHorizontal: spacing.lg,
            paddingTop: Platform.OS === 'ios' ? 54 : spacing.md,
            paddingBottom: spacing.md,
            backgroundColor: colors.surface,
            borderBottomWidth: 1,
            borderBottomColor: colors.border,
            gap: spacing.sm,
          }}
        >
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
            <Icon name="shield" size={15} color={colors.accent} />
            <Text numberOfLines={1} style={[typography.headline, { color: colors.text, flexShrink: 1 }]}>
              {title}
            </Text>
          </View>
          <View style={{ flexDirection: 'row', alignItems: 'center', gap: spacing.xs }}>
            {html ? (
              <Pressable
                onPress={() => setShowSource((s) => !s)}
                style={{
                  paddingHorizontal: spacing.sm,
                  paddingVertical: 6,
                  borderRadius: radius.sm,
                  borderWidth: 1,
                  borderColor: colors.border,
                }}
              >
                <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                  {showSource ? 'Preview' : 'Source'}
                </Text>
              </Pressable>
            ) : null}
            <Pressable
              onPress={onClose}
              style={{
                paddingHorizontal: spacing.md,
                paddingVertical: 6,
                borderRadius: radius.sm,
                backgroundColor: colors.surfaceRaised,
                borderWidth: 1,
                borderColor: colors.border,
              }}
            >
              <Text style={[typography.subhead, { color: colors.text, fontWeight: '600' }]}>
                Close
              </Text>
            </Pressable>
          </View>
        </View>

        {error ? (
          <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', padding: spacing.xl }}>
            <Text style={[typography.subhead, { color: colors.danger, textAlign: 'center' }]}>
              {error}
            </Text>
          </View>
        ) : html === null ? (
          <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: spacing.sm }}>
            <ActivityIndicator color={colors.accent} />
            <Text style={[typography.caption, { color: colors.textMuted }]}>
              Loading sandboxed mockup…
            </Text>
          </View>
        ) : showSource ? (
          <ScrollView contentContainerStyle={{ padding: spacing.lg }}>
            <Text selectable style={[typography.mono, { color: colors.textSecondary, fontSize: 12 }]}>
              {html}
            </Text>
          </ScrollView>
        ) : (
          <View style={{ flex: 1 }}>
            <SandboxedHtmlSurface html={html} height={Platform.OS === 'web' ? 780 : 720} title={title} />
          </View>
        )}
      </View>
    </Modal>
  );
}
