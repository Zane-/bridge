import * as Clipboard from 'expo-clipboard';
import React, { useEffect, useMemo, useState } from 'react';
import { Modal, Platform, Pressable, ScrollView, Text, View } from 'react-native';

import { Badge } from '@/components/badge';
import { BridgeLoader } from '@/components/bridge-loader';
import { BridgeTextInput } from '@/components/bridge-text-input';
import { Icon } from '@/components/icon';
import { MIN_TOUCH_TARGET, radius, spacing, typography, useAppTheme } from '@/theme';
import type { FlowPack, FlowPackImportResult } from '@/types/flows';

export type FlowPackModalMode = 'export' | 'import';

export interface FlowPackModalProps {
  visible: boolean;
  mode: FlowPackModalMode;
  pack?: FlowPack | null;
  loading?: boolean;
  onClose: () => void;
  onCopySuccess?: (msg: string) => void;
  onImportPack?: (
    pack: FlowPack,
    options?: { new_flow_name?: string; new_flow_id?: string },
  ) => Promise<FlowPackImportResult>;
}

function parseFlowPackJson(raw: string): { pack: FlowPack | null; error: string | null } {
  const trimmed = raw.trim();
  if (!trimmed) return { pack: null, error: null };
  try {
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      return { pack: null, error: 'Flow pack must be a JSON object.' };
    }
    const flowYaml = typeof parsed.flow_yaml === 'string' ? parsed.flow_yaml : '';
    const flowId = typeof parsed.flow_id === 'string' ? parsed.flow_id : '';
    const flowName = typeof parsed.flow_name === 'string' ? parsed.flow_name : flowId || 'Imported Flow';
    if (!flowYaml.trim()) {
      return { pack: null, error: 'Missing required "flow_yaml" field.' };
    }
    const rawBlocks = Array.isArray(parsed.custom_blocks) ? parsed.custom_blocks : [];
    const pack: FlowPack = {
      schema: typeof parsed.schema === 'string' ? parsed.schema : 'bridge-flow-pack/v1',
      exported_at: typeof parsed.exported_at === 'string' ? parsed.exported_at : new Date().toISOString(),
      flow_id: flowId || 'imported-flow',
      flow_name: flowName,
      flow_yaml: flowYaml,
      custom_blocks: rawBlocks as FlowPack['custom_blocks'],
    };
    return { pack, error: null };
  } catch (err) {
    return {
      pack: null,
      error: err instanceof Error ? `Invalid JSON: ${err.message}` : 'Invalid JSON payload.',
    };
  }
}

export function FlowPackModal({
  visible,
  mode,
  pack = null,
  loading = false,
  onClose,
  onCopySuccess,
  onImportPack,
}: FlowPackModalProps) {
  const { colors } = useAppTheme();
  const [importJson, setImportJson] = useState('');
  const [renameInput, setRenameInput] = useState('');
  const [importing, setImporting] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [importSuccess, setImportSuccess] = useState<FlowPackImportResult | null>(null);

  useEffect(() => {
    if (!visible) return;
    setImportError(null);
    setImportSuccess(null);
    if (mode === 'import') {
      setImportJson('');
      setRenameInput('');
    }
  }, [visible, mode]);

  const serializedExport = useMemo(
    () => (pack ? JSON.stringify(pack, null, 2) : ''),
    [pack],
  );

  const parsedImport = useMemo(() => parseFlowPackJson(importJson), [importJson]);

  const handleCopyPack = async () => {
    if (!serializedExport) return;
    try {
      await Clipboard.setStringAsync(serializedExport);
      onCopySuccess?.(`Copied Flow Pack for "${pack?.flow_name || 'Flow'}"`);
    } catch {
      onCopySuccess?.('Could not access clipboard');
    }
  };

  const handleDownloadPackWeb = () => {
    if (Platform.OS !== 'web' || !serializedExport || typeof document === 'undefined') return;
    try {
      const blob = new Blob([serializedExport], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${pack?.flow_id || 'bridge-flow'}.flow-pack.json`;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      URL.revokeObjectURL(url);
      onCopySuccess?.(`Downloaded ${pack?.flow_id || 'bridge-flow'}.flow-pack.json`);
    } catch {
      // Fallback to clipboard copy
      void handleCopyPack();
    }
  };

  const handlePasteFromClipboard = async () => {
    try {
      const text = await Clipboard.getStringAsync();
      if (text) {
        setImportJson(text);
        setImportError(null);
      }
    } catch {
      // Ignore clipboard access failure
    }
  };

  const handleImport = async () => {
    if (!onImportPack || !parsedImport.pack) return;
    setImporting(true);
    setImportError(null);
    try {
      const customName = renameInput.trim();
      const res = await onImportPack(parsedImport.pack, {
        ...(customName ? { new_flow_name: customName } : {}),
      });
      setImportSuccess(res);
    } catch (err) {
      setImportError(err instanceof Error ? err.message : 'Failed to import Flow Pack');
    } finally {
      setImporting(false);
    }
  };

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
          testID="flow-pack-modal"
          style={{
            backgroundColor: colors.surface,
            borderRadius: radius.lg,
            borderCurve: 'continuous',
            borderWidth: 1,
            borderColor: colors.border,
            maxHeight: '88%',
            width: '100%',
            maxWidth: 640,
            alignSelf: 'center',
            overflow: 'hidden',
          }}
        >
          {/* Header */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              borderBottomWidth: 1,
              borderBottomColor: colors.border,
            }}
          >
            <View style={{ flexDirection: 'row', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
              <Icon
                name={mode === 'export' ? 'share' : 'upload'}
                size={16}
                color={colors.accent}
              />
              <Text
                numberOfLines={1}
                style={[typography.headline, { color: colors.text, flexShrink: 1 }]}
              >
                {mode === 'export' ? 'Export Flow Pack' : 'Import Flow Pack'}
              </Text>
            </View>
            <Pressable
              accessibilityRole="button"
              accessibilityLabel="Close flow pack modal"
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

          <ScrollView contentContainerStyle={{ padding: spacing.lg, gap: spacing.md }}>
            {mode === 'export' ? (
              loading ? (
                <View style={{ paddingVertical: spacing.xl, alignItems: 'center', gap: spacing.sm }}>
                  <BridgeLoader size="md" color={colors.accent} accessibilityLabel="Exporting flow pack" />
                  <Text style={[typography.caption, { color: colors.textMuted }]}>
                    Bundling flow YAML and custom blocks…
                  </Text>
                </View>
              ) : pack ? (
                <>
                  <View
                    style={{
                      backgroundColor: colors.surfaceMuted,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      gap: spacing.xs,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {pack.flow_name}
                      </Text>
                      <Badge label={pack.schema || 'bridge-flow-pack/v1'} tone="accent" mono />
                      <Badge
                        label={`${pack.custom_blocks.length} custom block${pack.custom_blocks.length === 1 ? '' : 's'}`}
                        tone="muted"
                      />
                    </View>
                    <Text style={[typography.caption, { color: colors.textMuted, lineHeight: 17 }]}>
                      Shareable `.bridge/flows/` bundle containing the Flow definition and all custom blocks it references.
                    </Text>
                  </View>

                  <View
                    style={{
                      backgroundColor: colors.canvas,
                      borderRadius: radius.md,
                      borderWidth: 1,
                      borderColor: colors.border,
                      padding: spacing.md,
                      maxHeight: 280,
                    }}
                  >
                    <ScrollView nestedScrollEnabled>
                      <Text
                        selectable
                        style={[typography.mono, { fontSize: 11.5, color: colors.textSecondary, lineHeight: 17 }]}
                      >
                        {serializedExport}
                      </Text>
                    </ScrollView>
                  </View>
                </>
              ) : (
                <Text style={[typography.caption, { color: colors.danger }]}>
                  Could not build Flow Pack for this workflow.
                </Text>
              )
            ) : (
              <>
                <View style={{ gap: spacing.xs }}>
                  <View
                    style={{
                      flexDirection: 'row',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      flexWrap: 'wrap',
                      gap: spacing.xs,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                      Paste Flow Pack JSON (`bridge-flow-pack/v1`)
                    </Text>
                    <Pressable
                      accessibilityRole="button"
                      onPress={() => void handlePasteFromClipboard()}
                      style={({ pressed }) => ({
                        flexDirection: 'row',
                        alignItems: 'center',
                        gap: 4,
                        paddingHorizontal: spacing.sm,
                        paddingVertical: 4,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.surfaceRaised,
                        opacity: pressed ? 0.8 : 1,
                      })}
                    >
                      <Icon name="clipboard" size={12} color={colors.textSecondary} />
                      <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '600' }]}>
                        Paste
                      </Text>
                    </Pressable>
                  </View>

                  <BridgeTextInput
                    testID="flow-pack-import-input"
                    value={importJson}
                    onChangeText={(next) => {
                      setImportJson(next);
                      setImportError(null);
                      setImportSuccess(null);
                    }}
                    placeholder='{"schema":"bridge-flow-pack/v1","flow_id":"...","flow_yaml":"...","custom_blocks":[]}'
                    placeholderTextColor={colors.textMuted}
                    multiline
                    numberOfLines={8}
                    autoCapitalize="none"
                    autoCorrect={false}
                    style={[
                      typography.mono,
                      {
                        minHeight: 160,
                        padding: spacing.sm + 2,
                        borderRadius: radius.md,
                        borderWidth: 1,
                        borderColor: parsedImport.error ? colors.dangerBorder : colors.border,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                        fontSize: 12,
                        textAlignVertical: 'top',
                      },
                    ]}
                  />
                </View>

                {parsedImport.error ? (
                  <View
                    style={{
                      padding: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.danger }]}>
                      {parsedImport.error}
                    </Text>
                  </View>
                ) : null}

                {parsedImport.pack ? (
                  <View
                    style={{
                      padding: spacing.md,
                      borderRadius: radius.md,
                      backgroundColor: colors.successSoft,
                      borderWidth: 1,
                      borderColor: colors.successBorder,
                      gap: spacing.xs,
                    }}
                  >
                    <View style={{ flexDirection: 'row', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                      <Icon name="check-circle" size={14} color={colors.success} />
                      <Text style={[typography.subhead, { color: colors.text, fontWeight: '700' }]}>
                        {parsedImport.pack.flow_name}
                      </Text>
                      <Badge label={parsedImport.pack.flow_id} tone="muted" mono />
                      <Badge
                        label={`${parsedImport.pack.custom_blocks.length} custom block${parsedImport.pack.custom_blocks.length === 1 ? '' : 's'}`}
                        tone="success"
                      />
                    </View>
                    <Text style={[typography.caption, { color: colors.textSecondary }]}>
                      Ready to import into this project.
                    </Text>
                  </View>
                ) : null}

                <View style={{ gap: 6 }}>
                  <Text style={[typography.caption, { color: colors.textSecondary, fontWeight: '700' }]}>
                    Optional rename on import
                  </Text>
                  <BridgeTextInput
                    value={renameInput}
                    onChangeText={setRenameInput}
                    placeholder={parsedImport.pack?.flow_name || 'Keep pack flow name'}
                    placeholderTextColor={colors.textMuted}
                    style={[
                      typography.subhead,
                      {
                        minHeight: 38,
                        paddingHorizontal: spacing.sm + 2,
                        borderRadius: radius.sm,
                        borderWidth: 1,
                        borderColor: colors.border,
                        backgroundColor: colors.canvas,
                        color: colors.text,
                      },
                    ]}
                  />
                </View>

                {importError ? (
                  <View
                    style={{
                      padding: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: colors.dangerSoft,
                      borderWidth: 1,
                      borderColor: colors.dangerBorder,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.danger }]}>{importError}</Text>
                  </View>
                ) : null}

                {importSuccess ? (
                  <View
                    style={{
                      padding: spacing.sm,
                      borderRadius: radius.sm,
                      backgroundColor: colors.successSoft,
                      borderWidth: 1,
                      borderColor: colors.successBorder,
                    }}
                  >
                    <Text style={[typography.caption, { color: colors.success, fontWeight: '700' }]}>
                      {`Imported "${importSuccess.flow.name}" (${importSuccess.imported_blocks.length} custom block${importSuccess.imported_blocks.length === 1 ? '' : 's'})`}
                    </Text>
                  </View>
                ) : null}
              </>
            )}
          </ScrollView>

          {/* Footer */}
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'flex-end',
              flexWrap: 'wrap',
              gap: spacing.xs + 2,
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm + 2,
              borderTopWidth: 1,
              borderTopColor: colors.border,
              backgroundColor: colors.surfaceMuted,
            }}
          >
            <Pressable
              accessibilityRole="button"
              onPress={onClose}
              style={({ pressed }) => ({
                minHeight: 36,
                paddingHorizontal: spacing.md,
                borderRadius: radius.sm,
                borderWidth: 1,
                borderColor: colors.border,
                backgroundColor: colors.surfaceRaised,
                alignItems: 'center',
                justifyContent: 'center',
                opacity: pressed ? 0.8 : 1,
              })}
            >
              <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                Close
              </Text>
            </Pressable>

            {mode === 'export' ? (
              <>
                {Platform.OS === 'web' && pack ? (
                  <Pressable
                    accessibilityRole="button"
                    onPress={handleDownloadPackWeb}
                    style={({ pressed }) => ({
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      minHeight: 36,
                      paddingHorizontal: spacing.md,
                      borderRadius: radius.sm,
                      borderWidth: 1,
                      borderColor: colors.border,
                      backgroundColor: colors.surfaceRaised,
                      opacity: pressed ? 0.8 : 1,
                    })}
                  >
                    <Icon name="download" size={13} color={colors.text} />
                    <Text style={[typography.caption, { color: colors.text, fontWeight: '600' }]}>
                      Download JSON
                    </Text>
                  </Pressable>
                ) : null}
                <Pressable
                  accessibilityRole="button"
                  testID="flow-pack-copy-btn"
                  disabled={!pack || loading}
                  onPress={() => void handleCopyPack()}
                  style={({ pressed }) => ({
                    flexDirection: 'row',
                    alignItems: 'center',
                    gap: 5,
                    minHeight: 36,
                    paddingHorizontal: spacing.md,
                    borderRadius: radius.sm,
                    backgroundColor: colors.accent,
                    opacity: !pack || loading ? 0.5 : pressed ? 0.82 : 1,
                  })}
                >
                  <Icon name="copy" size={13} color={colors.onAccent} />
                  <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                    Copy Pack JSON
                  </Text>
                </Pressable>
              </>
            ) : (
              <Pressable
                accessibilityRole="button"
                testID="flow-pack-import-submit-btn"
                disabled={!parsedImport.pack || importing}
                onPress={() => void handleImport()}
                style={({ pressed }) => ({
                  flexDirection: 'row',
                  alignItems: 'center',
                  gap: 5,
                  minHeight: 36,
                  paddingHorizontal: spacing.md,
                  borderRadius: radius.sm,
                  backgroundColor: colors.accent,
                  opacity: !parsedImport.pack || importing ? 0.5 : pressed ? 0.82 : 1,
                })}
              >
                <Icon name="upload" size={13} color={colors.onAccent} />
                <Text style={[typography.caption, { color: colors.onAccent, fontWeight: '700' }]}>
                  {importing ? 'Importing…' : 'Import Flow Pack'}
                </Text>
              </Pressable>
            )}
          </View>
        </Pressable>
      </Pressable>
    </Modal>
  );
}
