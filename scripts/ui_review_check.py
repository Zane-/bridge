#!/usr/bin/env python3
"""Static + geometric layout review checks for Bridge UI before shipping updates.

Enforces alignment & modal hygiene invariants across `app/src/`:
1. Every Expo Router modal screen (`presentation: 'modal'` in `_layout.tsx`) uses
   the shared `<ModalHeader>` primitive (or explicitly avoids iOS double top-inset)
   so centered titles align geometrically with the sheet grabber regardless of
   asymmetric left/right action widths.
2. `ModalHeader` preserves symmetric absolute-overlay centering (`left === right`).
3. No centered modal title uses flex-sibling `justifyContent: 'space-between'` next
   to unequal left/right buttons.
"""

from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
APP_SRC = ROOT / "app" / "src"

MODAL_SCREENS = [
    APP_SRC / "screens" / "hub-screen.tsx",
    APP_SRC / "screens" / "new-thread-screen.tsx",
]


def check_modal_header_primitive(errors: list[str]) -> None:
    mh = APP_SRC / "components" / "modal-header.tsx"
    if not mh.exists():
        errors.append("Missing shared geometric header primitive: app/src/components/modal-header.tsx")
        return
    text = mh.read_text()
    if "position: 'absolute'" not in text:
        errors.append("modal-header.tsx: centered title must use position: 'absolute' overlay")
    if "left: centerClearance" not in text or "right: centerClearance" not in text:
        errors.append("modal-header.tsx: centered title overlay must use symmetric left/right clearance")
    if "pointerEvents=\"none\"" not in text:
        errors.append("modal-header.tsx: centered title overlay must set pointerEvents='none' so buttons remain clickable")


def check_modal_screens(errors: list[str]) -> None:
    for path in MODAL_SCREENS:
        if not path.exists():
            errors.append(f"Expected modal screen missing: {path.relative_to(ROOT)}")
            continue
        text = path.read_text()
        if "ModalHeader" not in text:
            errors.append(
                f"{path.relative_to(ROOT)}: modal screen must use <ModalHeader> for guaranteed geometric title centering"
            )
        # Catch accidental iOS double top-padding on pageSheet modals.
        if re.search(r"paddingTop:\s*insets\.top\b", text):
            errors.append(
                f"{path.relative_to(ROOT)}: avoid raw 'paddingTop: insets.top' on iOS modal sheets (causes double top gap)"
            )

    item_detail = APP_SRC / "screens" / "item-detail-screen.tsx"
    if item_detail.exists():
        text = item_detail.read_text()
        if re.search(r"paddingTop:\s*insets\.top\b", text):
            errors.append(
                f"{item_detail.relative_to(ROOT)}: avoid raw 'paddingTop: insets.top' on iOS modal sheets"
            )


def check_badge_and_container_wrapping(errors: list[str]) -> None:
    badge = APP_SRC / "components" / "badge.tsx"
    if not badge.exists():
        errors.append("Missing shared Badge primitive: app/src/components/badge.tsx")
    else:
        text = badge.read_text()
        if "maxWidth: '100%'" not in text and 'maxWidth: "100%"' not in text:
            errors.append("badge.tsx: Badge container must set maxWidth: '100%' so long labels never overflow cards")
        if "flexShrink: 1" not in text:
            errors.append("badge.tsx: Badge container and label must set flexShrink: 1 so pills shrink inside narrow cards")

    item_detail = APP_SRC / "screens" / "item-detail-screen.tsx"
    if item_detail.exists():
        text = item_detail.read_text()
        if "BLOCKED BY" in text:
            idx = text.find("BLOCKED BY")
            snippet = text[idx : idx + 1000]
            if "maxWidth: '100%'" not in snippet and 'maxWidth: "100%"' not in snippet:
                errors.append(
                    "item-detail-screen.tsx: BLOCKED BY pill must set maxWidth: '100%' so long blocker titles wrap inside their card"
                )
            if "flexShrink: 1" not in snippet:
                errors.append(
                    "item-detail-screen.tsx: BLOCKED BY pill and label must set flexShrink: 1 so long blocker titles never overflow"
                )

    # Guard against the Yoga flexbox overflow trap: a horizontal space-between row without
    # `flexWrap: 'wrap'` containing a wrapping badge group without `flex: 1` / `flexShrink: 1`.
    for path in sorted(APP_SRC.rglob("*.tsx")):
        lines = path.read_text().splitlines()
        for i, line in enumerate(lines):
            if "justifyContent: 'space-between'" not in line and 'justifyContent: "space-between"' not in line:
                continue
            outer_style = "\n".join(lines[max(0, i - 4) : min(len(lines), i + 7)])
            if "flexWrap" in outer_style:
                continue
            window = lines[i : min(len(lines), i + 18)]
            for k in range(1, len(window)):
                inner = window[k]
                if "flexDirection: 'row'" not in inner and 'flexDirection: "row"' not in inner:
                    continue
                inner_style = "\n".join(window[k : min(len(window), k + 7)])
                if "flexWrap" not in inner_style:
                    continue
                if "flex: 1" in inner_style or "flexShrink: 1" in inner_style:
                    continue
                between = "\n".join(window[1:k])
                if "flex: 1" in between:
                    continue
                body = "\n".join(window[k : min(len(window), k + 14)])
                if "<Badge" in body:
                    rel = path.relative_to(ROOT)
                    errors.append(
                        f"{rel}:{i + k + 1}: flexWrap badge row inside non-wrapping space-between row must set flex: 1 + minWidth: 0 (or add flexWrap: 'wrap' to outer row)"
                    )


def check_text_input_vertical_centering(errors: list[str]) -> None:
    primitive = APP_SRC / "components" / "bridge-text-input.tsx"
    helper = APP_SRC / "lib" / "text-input-style.ts"
    if not primitive.exists():
        errors.append("Missing shared TextInput primitive: app/src/components/bridge-text-input.tsx")
    else:
        text = primitive.read_text()
        if "justifyContent: 'center'" not in text and 'justifyContent: "center"' not in text:
            errors.append("bridge-text-input.tsx: single-line wrapper must set justifyContent: 'center'")
        if "paddingVertical: 0" not in text:
            errors.append("bridge-text-input.tsx: inner single-line RNTextInput must reset paddingVertical: 0")
        if "textAlignVertical: 'center'" not in text and 'textAlignVertical: "center"' not in text:
            errors.append("bridge-text-input.tsx: inner single-line RNTextInput must set textAlignVertical: 'center'")
        if 'key="singleline"' not in text and "key='singleline'" not in text:
            errors.append("bridge-text-input.tsx: single-line RNTextInput must set key='singleline' to avoid iOS Fabric multiline view recycling")
        if "useIosOverlayPlaceholder" not in text:
            errors.append("bridge-text-input.tsx: must keep iOS overlay placeholder to prevent UITextField vertical shift and descender clipping")

    if not helper.exists():
        errors.append("Missing TextInput style splitter: app/src/lib/text-input-style.ts")
    else:
        helper_text = helper.read_text()
        if "'lineHeight'" not in helper_text and '"lineHeight"' not in helper_text:
            errors.append("text-input-style.ts: must strip 'lineHeight' on single-line inputs to avoid iOS placeholder drop")

    # Enforce <BridgeTextInput> across app/src so raw <TextInput> cannot regress iOS placeholder centering.
    allowed_raw = {
        "bridge-text-input.tsx",
        "mention-composer.tsx",
        "select-text-modal.tsx",
    }
    for path in sorted(APP_SRC.rglob("*.tsx")):
        if path.name in allowed_raw:
            continue
        lines = path.read_text().splitlines()
        for idx, line in enumerate(lines, start=1):
            if re.search(r"<TextInput\b", line):
                rel = path.relative_to(ROOT)
                errors.append(
                    f"{rel}:{idx}: use <BridgeTextInput> instead of raw <TextInput> so single-line placeholders stay vertically centered on iOS/Android/Web"
                )


def check_custom_loaders_and_refresh(errors: list[str]) -> None:
    loader = APP_SRC / "components" / "bridge-loader.tsx"
    refresh = APP_SRC / "components" / "bridge-refresh-scroll-view.tsx"
    if not loader.exists():
        errors.append("Missing shared Matrix Wave loader: app/src/components/bridge-loader.tsx")
    if not refresh.exists():
        errors.append(
            "Missing custom pull-to-refresh ScrollView: app/src/components/bridge-refresh-scroll-view.tsx"
        )
    for path in sorted(APP_SRC.rglob("*.tsx")):
        lines = path.read_text().splitlines()
        for idx, line in enumerate(lines, start=1):
            rel = path.relative_to(ROOT)
            if re.search(r"<RefreshControl\b", line):
                errors.append(
                    f"{rel}:{idx}: use <BridgeRefreshScrollView> instead of stock <RefreshControl> so pull-to-refresh renders BridgeLoader"
                )
            if re.search(r"<ActivityIndicator\b", line):
                errors.append(
                    f"{rel}:{idx}: use <BridgeLoader> instead of stock <ActivityIndicator> for loading language consistency"
                )


def check_switch_contrast(errors: list[str]) -> None:
    primitive = APP_SRC / "components" / "bridge-switch.tsx"
    if not primitive.exists():
        errors.append("Missing shared Switch primitive: app/src/components/bridge-switch.tsx")
    else:
        text = primitive.read_text()
        if "ios_backgroundColor" not in text:
            errors.append("bridge-switch.tsx: must set ios_backgroundColor so off switches stay visible in Light Mode on iOS")
        if "switchTrackOff" not in text:
            errors.append("bridge-switch.tsx: must use colors.switchTrackOff for high-contrast off-state tracks")
    for path in sorted(APP_SRC.rglob("*.tsx")):
        if path.name == "bridge-switch.tsx":
            continue
        lines = path.read_text().splitlines()
        for idx, line in enumerate(lines, start=1):
            if re.search(r"<Switch\b", line):
                rel = path.relative_to(ROOT)
                errors.append(
                    f"{rel}:{idx}: use <BridgeSwitch> instead of raw <Switch> so off-state tracks stay visible in Light Mode"
                )


def check_modal_swipe_dismissal(errors: list[str]) -> None:
    """Every iOS pageSheet/formSheet <Modal> must set allowSwipeDismissal so UIKit tracks the finger smoothly."""
    modal_tag_re = re.compile(r"<Modal\b[^>]*>", re.DOTALL)
    for path in sorted(APP_SRC.rglob("*.tsx")):
        text = path.read_text()
        for match in modal_tag_re.finditer(text):
            tag = match.group(0)
            if "pageSheet" not in tag and "formSheet" not in tag:
                continue
            if "allowSwipeDismissal" not in tag:
                line = text.count("\n", 0, match.start()) + 1
                rel = path.relative_to(ROOT)
                errors.append(
                    f"{rel}:{line}: iOS pageSheet/formSheet <Modal> must set allowSwipeDismissal={{Platform.OS === 'ios'}} so dragging down glides smoothly instead of rubber-banding and snapping"
                )


def check_segmented_tab_style(errors: list[str]) -> None:
    """Segmented tab switchers must match Chat's active tab style (colors.accentSoft + colors.accentBorder + colors.accent)."""
    pressable_re = re.compile(r"<Pressable\b[^>]*accessibilityRole=\"tab\"[^>]*>", re.DOTALL)
    for path in sorted(APP_SRC.rglob("*.tsx")):
        if path.name == "_layout.web.tsx":
            continue
        text = path.read_text()
        for match in pressable_re.finditer(text):
            tag = match.group(0)
            if re.search(r"backgroundColor\s*:\s*(?:active|selected)\s*\?\s*colors\.surface\b", tag):
                line = text.count("\n", 0, match.start()) + 1
                rel = path.relative_to(ROOT)
                errors.append(
                    f"{rel}:{line}: active tab in segmented switcher must use colors.accentSoft + colors.accentBorder (Chat standard) instead of colors.surface"
                )


def check_tab_bar_scroll_clearance(errors: list[str]) -> None:
    """TabScreenFrame and BridgeRefreshScrollView must maintain systemic bottom tab-bar clearance."""
    frame = APP_SRC / "components" / "tab-screen-frame.tsx"
    scroller = APP_SRC / "components" / "bridge-refresh-scroll-view.tsx"
    if not frame.exists():
        errors.append("Missing shared tab frame: app/src/components/tab-screen-frame.tsx")
    else:
        text = frame.read_text()
        if "TabBarInsetContext" not in text or "useTabBarBottomInset" not in text:
            errors.append(
                "tab-screen-frame.tsx: must provide TabBarInsetContext and export useTabBarBottomInset() for systemic bottom tab-bar scroll clearance"
            )
    if scroller.exists():
        text = scroller.read_text()
        if "useTabBarBottomInset" not in text:
            errors.append(
                "bridge-refresh-scroll-view.tsx: must consume useTabBarBottomInset() so tab lists always scroll clear above the bottom navbar"
            )


def main() -> int:
    errors: list[str] = []
    check_modal_header_primitive(errors)
    check_modal_screens(errors)
    check_modal_swipe_dismissal(errors)
    check_badge_and_container_wrapping(errors)
    check_text_input_vertical_centering(errors)
    check_custom_loaders_and_refresh(errors)
    check_switch_contrast(errors)
    check_segmented_tab_style(errors)
    check_tab_bar_scroll_clearance(errors)

    if errors:
        print("UI alignment & layout check FAILED:")
        for err in errors:
            print(f"  - {err}")
        return 1

    print(
        "UI alignment & layout check passed (ModalHeader centering, modal insets, iOS sheet swipe dismissal, container badge-wrap, TextInput centering, switch contrast, segmented tab style, tab-bar scroll clearance, and custom loader/refresh guards verified)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
