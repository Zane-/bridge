import React from 'react';
import { Switch as RNSwitch, type SwitchProps } from 'react-native';

import { useAppTheme } from '@/theme';

export type BridgeSwitchTone = 'accent' | 'warning' | 'success';

export interface BridgeSwitchProps extends SwitchProps {
  /** Semantic active track color (defaults to `'accent'`). */
  tone?: BridgeSwitchTone;
}

/**
 * Theme-aware `<Switch>` wrapper that always applies `ios_backgroundColor`, `trackColor`, and
 * `thumbColor` from the active Bridge palette so off-state switches stay clearly visible in Light
 * Mode even when iOS system appearance is Dark Mode.
 */
export function BridgeSwitch({
  tone = 'accent',
  trackColor,
  ios_backgroundColor,
  thumbColor,
  ...rest
}: BridgeSwitchProps) {
  const { colors } = useAppTheme();
  const onColor =
    tone === 'warning'
      ? colors.warning
      : tone === 'success'
        ? colors.success
        : colors.accent;
  const offColor = trackColor?.false ?? colors.switchTrackOff;
  const activeColor = trackColor?.true ?? onColor;

  return (
    <RNSwitch
      {...rest}
      trackColor={{ false: offColor, true: activeColor }}
      ios_backgroundColor={ios_backgroundColor ?? offColor}
      thumbColor={thumbColor ?? '#ffffff'}
    />
  );
}
