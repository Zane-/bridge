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
