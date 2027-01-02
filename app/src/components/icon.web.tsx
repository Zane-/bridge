import React from 'react';

import type { IconName, IconProps } from './icon.ios';

export type { IconName, IconProps };

function renderPaths(name: IconName, filled: boolean): React.ReactNode {
  switch (name) {
    case 'now':
      return (
        <path
          d="M13 2L4.5 13.5H11L10 22L19.5 10.5H13L13 2Z"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'chat':
      return (
        <>
          <path
            d="M4 6.5A2.5 2.5 0 0 1 6.5 4h11A2.5 2.5 0 0 1 20 6.5v7A2.5 2.5 0 0 1 17.5 16H10l-4.5 3.5V16H6.5A2.5 2.5 0 0 1 4 13.5v-7Z"
            fill={filled ? 'currentColor' : 'none'}
          />
        </>
      );
    case 'reviews':
      return (
        <>
          <path
            d="M12 3l7 3v5.5c0 4.5-3 8-7 9.5-4-1.5-7-5-7-9.5V6l7-3Z"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path
            d="M9 12.2l2 2 4.2-4.2"
            stroke={filled ? '#0b0f19' : 'currentColor'}
            fill="none"
          />
        </>
      );
    case 'board':
      return (
        <>
          <rect x="3.5" y="4" width="4.5" height="16" rx="1.2" fill={filled ? 'currentColor' : 'none'} />
          <rect x="9.75" y="4" width="4.5" height="11" rx="1.2" fill={filled ? 'currentColor' : 'none'} />
          <rect x="16" y="4" width="4.5" height="14" rx="1.2" fill={filled ? 'currentColor' : 'none'} />
        </>
      );
    case 'flows':
      return (
        <>
          <circle cx="6.5" cy="6" r="2.4" fill={filled ? 'currentColor' : 'none'} />
          <circle cx="17.5" cy="7.5" r="2.4" fill={filled ? 'currentColor' : 'none'} />
          <circle cx="6.5" cy="18" r="2.4" fill={filled ? 'currentColor' : 'none'} />
          <path d="M6.5 8.4v7.2M17.5 9.9c0 3.2-2.6 4.6-11 4.9" />
        </>
      );
    case 'play':
      return (
        <path
          d="M7.5 5.5l11 6.5-11 6.5V5.5Z"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'hub':
      return (
        <>
          <circle cx="9.5" cy="9" r="3" />
          <path d="M4 19a5.5 5.5 0 0 1 11 0" />
          <circle cx="16.5" cy="10.5" r="2.2" />
          <path d="M16 14.5c2 0 3.8 1.2 4.5 3.5" />
        </>
      );
    case 'check':
      return <path d="M5 12.5l4.5 4.5L19 7.5" />;
    case 'check-circle':
      return (
        <>
          <circle cx="12" cy="12" r="9" />
          <path d="M8.5 12.2l2.3 2.3 4.8-4.8" />
        </>
      );
    case 'x-circle':
      return (
        <>
          <circle cx="12" cy="12" r="9" />
          <path d="M9 9l6 6M15 9l-6 6" />
        </>
      );
    case 'clock':
      return (
        <>
          <circle cx="12" cy="12" r="9" />
          <path d="M12 7.5V12l3 2" />
        </>
      );
    case 'alert':
      return (
        <>
          <path d="M12 3.5L21 19.5H3L12 3.5Z" />
          <path d="M12 9.5v4.5M12 16.8v.2" />
        </>
      );
    case 'sparkles':
      return (
        <path
          d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8L12 3Z"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'code-branch':
      return (
        <>
          <circle cx="7" cy="6" r="2.2" />
          <circle cx="7" cy="18" r="2.2" />
          <circle cx="17" cy="8" r="2.2" />
          <path d="M7 8.2v7.6M17 10.2c0 3.5-2.5 5-10 5.3" />
        </>
      );
    case 'copy':
      return (
        <>
          <rect x="9" y="9" width="11" height="11" rx="2" />
          <path d="M6 15H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v1" />
        </>
      );
    case 'external-link':
      return (
        <>
          <path d="M14 4h6v6M10 14L20 4" />
          <path d="M18 13v5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h5" />
        </>
      );
    case 'send':
      return (
        <>
          <circle cx="12" cy="12" r="9.5" fill="currentColor" stroke="none" />
          <path d="M12 16V8M8.5 11.5L12 8l3.5 3.5" stroke="#0b0f19" strokeWidth="2.1" />
        </>
      );
    case 'plus':
      return <path d="M12 5v14M5 12h14" />;
    case 'pin':
      return (
        <path
          d="M9 4h6l-1 5 3 3v1.5H7V12l3-3-1-5ZM12 13.5V20"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'lock':
      return (
        <>
          <rect x="5" y="10.5" width="14" height="9.5" rx="2" />
          <path d="M8 10.5V7.5a4 4 0 0 1 8 0v3" />
        </>
      );
    case 'refresh':
      return (
        <>
          <path d="M20 12a8 8 0 1 1-2.34-5.66" />
          <path d="M20 4v4.5h-4.5" />
        </>
      );
    case 'sun':
      return (
        <>
          <circle cx="12" cy="12" r="4" />
          <path d="M12 3v2M12 19v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M3 12h2M19 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" />
        </>
      );
    case 'moon':
      return <path d="M19.5 14.2A7.5 7.5 0 0 1 9.8 4.5a7.5 7.5 0 1 0 9.7 9.7Z" />;
    case 'chevron-right':
      return <path d="M9.5 6l6 6-6 6" />;
    case 'chevron-down':
      return <path d="M6 9.5l6 6 6-6" />;
    case 'chevron-up':
      return <path d="M6 14.5l6-6 6 6" />;
    case 'chevron-left':
      return <path d="M14.5 6l-6 6 6 6" />;
    case 'close':
      return <path d="M6 6l12 12M18 6L6 18" />;
    case 'shield':
      return (
        <>
          <path d="M12 3l7 3v5.5c0 4.5-3 8-7 9.5-4-1.5-7-5-7-9.5V6l7-3Z" />
          <path d="M9 12l2 2 4-4" />
        </>
      );
    case 'terminal':
      return (
        <>
          <rect
            x="3"
            y="4.5"
            width="18"
            height="15"
            rx="2.5"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path
            d="M7.5 10l3 2.5-3 2.5M12.5 15h4"
            stroke={filled ? '#0b1220' : 'currentColor'}
            strokeWidth={filled ? 2.1 : 1.85}
          />
        </>
      );
    case 'hash':
      return <path d="M9.5 4.5L7.5 19.5M16.5 4.5L14.5 19.5M4.5 9.5h15M3.5 14.5h15" />;
    case 'message':
      return (
        <path
          d="M4.5 6.5A2 2 0 0 1 6.5 4.5h11a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H10l-4 3v-3h-.5a1 1 0 0 1-1-1v-9Z"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'user':
      return (
        <>
          <circle cx="12" cy="8.5" r="3.5" />
          <path d="M5.5 19.5a6.5 6.5 0 0 1 13 0" />
        </>
      );
    case 'logout':
      return (
        <>
          <path d="M10 4.5H6a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h4" />
          <path d="M14.5 8l4 4-4 4M18.5 12H9" />
        </>
      );
    case 'quote':
      return (
        <>
          <path d="M4.5 7h15M4.5 12h10.5M4.5 17h12.5" />
          <path d="M17.5 12v5" strokeWidth={2.2} />
        </>
      );
    case 'reply':
      return (
        <>
          <path d="M9 8L4 12.5 9 17" />
          <path d="M4.5 12.5H14a6 6 0 0 1 6 6v.5" />
        </>
      );
    case 'paperclip':
      return (
        <path d="M21 11.5l-8.8 8.8a5 5 0 0 1-7.1-7.1l9.2-9.2a3.3 3.3 0 0 1 4.7 4.7l-9.2 9.2a1.7 1.7 0 0 1-2.4-2.4l8.4-8.4" />
      );
    case 'photo':
      return (
        <>
          <rect x="3.5" y="5" width="17" height="14" rx="2.5" />
          <circle cx="8.8" cy="10" r="1.5" />
          <path d="M20.5 15.5l-4.5-4.5-6.5 6.5" />
        </>
      );
    case 'clipboard':
      return (
        <>
          <rect
            x="6"
            y="5"
            width="12"
            height="15.5"
            rx="2"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path d="M9 5V3.5h6V5" />
          {filled ? (
            <path d="M9.5 11h5M9.5 14.5h3.5" stroke="#0b1220" strokeWidth={1.8} />
          ) : null}
        </>
      );
    case 'file':
      return (
        <>
          <path d="M14 3.5H7a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8.5L14 3.5Z" />
          <path d="M14 3.5v5h5M8.5 13h7M8.5 16.5h5" />
        </>
      );
    case 'bell':
      return (
        <>
          <path
            d="M18 9a6 6 0 1 0-12 0c0 5-2 6.5-2 6.5h16S18 14 18 9Z"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path d="M10.3 19a1.9 1.9 0 0 0 3.4 0" />
        </>
      );
    case 'search':
      return (
        <>
          <circle cx="11" cy="11" r="6.5" />
          <path d="M16 16l4.5 4.5" />
        </>
      );
    case 'more':
      return (
        <>
          <circle cx="5.5" cy="12" r="1.5" fill="currentColor" stroke="none" />
          <circle cx="12" cy="12" r="1.5" fill="currentColor" stroke="none" />
          <circle cx="18.5" cy="12" r="1.5" fill="currentColor" stroke="none" />
        </>
      );
    case 'link':
      return (
        <>
          <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
          <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
        </>
      );
    case 'select-text':
      return (
        <>
          <path d="M9 4h6M9 20h6M12 4v16" />
        </>
      );
    case 'settings':
      return (
        <>
          <circle cx="12" cy="12" r="3.2" fill={filled ? 'currentColor' : 'none'} />
          <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z" />
        </>
      );
    case 'edit':
      return (
        <>
          <path d="M16.862 4.487l2.651 2.651L8.15 18.5H5.5v-2.65L16.862 4.487Z" />
          <path d="M14.5 6.85l2.65 2.65" />
        </>
      );
    case 'broadcast':
      return (
        <>
          <circle cx="12" cy="12" r="2.1" fill="currentColor" stroke="none" />
          <path d="M8.5 8.5a5 5 0 0 0 0 7" />
          <path d="M15.5 8.5a5 5 0 0 1 0 7" />
          <path d="M5.6 5.6a9 9 0 0 0 0 12.8" />
          <path d="M18.4 5.6a9 9 0 0 1 0 12.8" />
        </>
      );
    case 'paperplane':
      return (
        <>
          <path
            d="M21 3 10 14"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
          <path
            d="M21 3 14.2 21l-4.2-7-7-4.2L21 3Z"
            fill={filled ? 'currentColor' : 'none'}
            strokeLinejoin="round"
          />
        </>
      );
    case 'mic':
      return (
        <>
          <rect x="9" y="3" width="6" height="11" rx="3" fill={filled ? 'currentColor' : 'none'} />
          <path d="M5 10.5a7 7 0 0 0 14 0M12 17.5V21M8.5 21h7" />
        </>
      );
    case 'mic-off':
      return (
        <>
          <path d="M9 5.5A3 3 0 0 1 15 6v4.5M15 14a3 3 0 0 1-5.2 2M5 10.5a7 7 0 0 0 11.4 5.4M18.9 10.5a7 7 0 0 1-.8 3.2M12 17.5V21M8.5 21h7M3.5 3.5l17 17" />
        </>
      );
    case 'phone':
      return (
        <path
          d="M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72 12.84 12.84 0 0 0 .7 2.81 2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 6 6l1.27-1.27a2 2 0 0 1 2.11-.45 12.84 12.84 0 0 0 2.81.7A2 2 0 0 1 22 16.92Z"
          fill={filled ? 'currentColor' : 'none'}
        />
      );
    case 'phone-down':
      return (
        <>
          <path d="M4.5 14.5c4.5-3.8 10.5-3.8 15 0" />
          <path d="M4.5 14.5l-.8 3a1.5 1.5 0 0 0 1.4 1.9l2.4-.2a1.5 1.5 0 0 0 1.4-1.5v-1.6" />
          <path d="M19.5 14.5l.8 3a1.5 1.5 0 0 1-1.4 1.9l-2.4-.2a1.5 1.5 0 0 1-1.4-1.5v-1.6" />
        </>
      );
    case 'waveform':
      return <path d="M4 12h2M8.5 8v8M12 5v14M15.5 8v8M20 12h-2" />;
    case 'ptt':
      return (
        <>
          <rect x="3" y="9" width="18" height="7" rx="2.5" fill={filled ? 'currentColor' : 'none'} />
          <path d="M7.5 12.5h9M12 4.5v2.5" />
        </>
      );
    case 'stop-square':
      return <rect x="6.5" y="6.5" width="11" height="11" rx="2.2" fill="currentColor" stroke="none" />;
    case 'info':
      return (
        <>
          <circle cx="12" cy="12" r="9" />
          <path d="M12 11v5M12 8h.01" />
        </>
      );
    case 'expand':
      return <path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7" />;
    case 'arrow-up':
      return <path d="M12 18V6M6.5 11.5L12 6l5.5 5.5" strokeWidth={2.2} />;
    case 'bug':
      return (
        <>
          <rect x="8" y="8" width="8" height="10" rx="4" fill={filled ? 'currentColor' : 'none'} />
          <path d="M9.5 8V6.5a2.5 2.5 0 0 1 5 0V8M4.5 10.5l3.5 1.5M19.5 10.5L16 12M4.5 15.5l3.5-1M19.5 15.5L16 14.5M5 6.5l3 2M19 6.5l-3 2" />
        </>
      );
    case 'layers':
      return (
        <>
          <path
            d="M12 3.5L3.5 8 12 12.5 20.5 8 12 3.5Z"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path d="M3.5 12.5L12 17l8.5-4.5M3.5 16.5L12 21l8.5-4.5" />
        </>
      );
    case 'trash':
      return (
        <>
          <path d="M4.5 7h15M9.5 7V4.5h5V7" />
          <path
            d="M6.5 7l1 12.5a1.5 1.5 0 0 0 1.5 1.5h6a1.5 1.5 0 0 0 1.5-1.5L17.5 7"
            fill={filled ? 'currentColor' : 'none'}
          />
          <path d="M10 11v6M14 11v6" stroke={filled ? '#0b0f19' : 'currentColor'} />
        </>
      );
    case 'pause':
      return (
        <>
          <circle cx="12" cy="12" r="9" fill={filled ? 'currentColor' : 'none'} />
          <path
            d="M9.75 8.75v6.5M14.25 8.75v6.5"
            stroke={filled ? '#0b0f19' : 'currentColor'}
            strokeWidth={2.1}
          />
        </>
      );
    case 'filter':
      return <path d="M4 6.5h16M7 12h10M10 17.5h4" />;
    case 'sort':
      return (
        <>
          <path d="M8 5v14M4.5 8.5L8 5l3.5 3.5" />
          <path d="M16 19V5M12.5 15.5L16 19l3.5-3.5" />
        </>
      );
    case 'archive':
      return (
        <>
          <rect x="3.5" y="4.5" width="17" height="4" rx="1" fill={filled ? 'currentColor' : 'none'} />
          <path d="M5 8.5v9.5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8.5M10 13h4" />
        </>
      );
    case 'theme-system':
      return (
        <>
          <circle cx="12" cy="12" r="8.5" />
          <path d="M12 3.5a8.5 8.5 0 0 0 0 17V3.5Z" fill="currentColor" stroke="none" />
        </>
      );
    case 'share':
      return (
        <>
          <path d="M12 3.5v11M8 7.5L12 3.5l4 4" />
          <path d="M5 13.5v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5" />
        </>
      );
    case 'download':
      return (
        <>
          <path d="M12 4v11M7.5 11.5L12 16l4.5-4.5" />
          <path d="M5 19.5h14" />
        </>
      );
    case 'upload':
      return (
        <>
          <path d="M12 16V5M7.5 9.5L12 5l4.5 4.5" />
          <path d="M5 19.5h14" />
        </>
      );
    case 'diff':
      return (
        <>
          <path d="M4 8h16M16 4l4 4-4 4" />
          <path d="M20 16H4M8 20l-4-4 4-4" />
        </>
      );
    default: {
      const _exhaustive: never = name;
      return _exhaustive;
    }
  }
}

export function Icon({ name, size = 18, color, filled = false }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke={color}
      strokeWidth={1.85}
      strokeLinecap="round"
      strokeLinejoin="round"
      style={{ display: 'block', flexShrink: 0, color }}
      aria-hidden="true"
    >
      {renderPaths(name, filled)}
    </svg>
  );
}
