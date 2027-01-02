# Bridge Universal App (Web + iOS)

Single Expo Router (React Native + Web) application powering both:
- The embedded zero-CDN Bridge Web app (`app/dist/`, compiled into `bridge-server` via `include_dir`)
- The native iOS app via Expo Go (`npx expo start`)

## Commands

```bash
npm install
npx tsc --noEmit
npm run export:web   # builds app/dist/ for bridge-server (not in git)
npx expo start       # launch Expo Go dev server for iOS
```

## Voice calls on iPhone

Call audio uses native WebRTC, which Expo Go doesn't include. In Expo Go the app
runs as before, without audio. To talk and listen, build the app itself:

```bash
npx expo run:ios --device   # needs Xcode, CocoaPods and a signing team
```

The iPhone needs Tailscale on to reach LiveKit (see `docs/voice-setup.md`).
