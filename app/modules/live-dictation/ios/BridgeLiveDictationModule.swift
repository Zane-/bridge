import AVFoundation
import CryptoKit
import ExpoModulesCore
import QuartzCore
import Speech

private struct DictationStartOptions: Sendable {
  static let maxContextualStrings = 150
  static let maxCustomPhrases = 60

  let localeId: String?
  let contextualStrings: [String]
  let customPhrases: [String]

  static func parse(_ raw: [String: Any]?) -> DictationStartOptions {
    guard let raw = raw else {
      return DictationStartOptions(localeId: nil, contextualStrings: [], customPhrases: [])
    }
    let trimmedLocale = (raw["locale"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
    let localeId = (trimmedLocale?.isEmpty == false) ? trimmedLocale : nil
    return DictationStartOptions(
      localeId: localeId,
      contextualStrings: sanitizeList(raw["contextualStrings"], limit: maxContextualStrings),
      customPhrases: sanitizeList(raw["customPhrases"], limit: maxCustomPhrases)
    )
  }

  private static func sanitizeList(_ value: Any?, limit: Int) -> [String] {
    guard let items = value as? [Any], limit > 0 else { return [] }
    var result: [String] = []
    var seen = Set<String>()
    result.reserveCapacity(min(items.count, limit))
    for item in items {
      guard let str = item as? String else { continue }
      let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !trimmed.isEmpty, seen.insert(trimmed).inserted else { continue }
      result.append(trimmed)
      if result.count >= limit { break }
    }
    return result
  }
}

private struct TranscriptSegmentPayload: Sendable {
  let substring: String
  let alternatives: [String]
  let confidence: Double

  func toDictionary() -> [String: Any] {
    ["substring": substring, "alternatives": alternatives, "confidence": confidence]
  }
}

@available(iOS 17.0, *)
private final class CustomLanguageModelCache: @unchecked Sendable {
  private static let cacheDirName = "BridgeDictationLM"
  private static let maxCachedModels = 6

  private let lock = NSLock()
  private var readyConfigs: [String: SFSpeechLanguageModel.Configuration] = [:]
  private var failedKeys = Set<String>()
  private var isCompiling = false
  private var activeCompileKey: String?

  /// Returns a compiled LM config immediately if ready on disk; otherwise starts non-blocking
  /// background compilation (at most one compile in flight) and returns nil immediately.
  func readyConfigurationOrPrepare(locale: Locale, phrases: [String]) -> SFSpeechLanguageModel.Configuration? {
    let normalized = Array(Set(phrases)).sorted()
    guard !normalized.isEmpty, let cacheDir = Self.cacheDirectory() else { return nil }

    let key = Self.cacheKey(localeIdentifier: locale.identifier, phrases: normalized)
    let paths = Self.paths(in: cacheDir, key: key)
    let fm = FileManager.default

    var shouldCompile = false
    let ready: SFSpeechLanguageModel.Configuration? = lock.withLock {
      if let cached = readyConfigs[key] {
        let vocabOk = cached.vocabulary.map { fm.fileExists(atPath: $0.path) } ?? true
        if fm.fileExists(atPath: cached.languageModel.path) && fm.fileExists(atPath: paths.marker.path) && vocabOk {
          return cached
        }
        readyConfigs.removeValue(forKey: key)
      }
      if activeCompileKey != key,
         fm.fileExists(atPath: paths.marker.path),
         fm.fileExists(atPath: paths.model.path) {
        let vocab = fm.fileExists(atPath: paths.vocab.path) ? paths.vocab : nil
        let config = SFSpeechLanguageModel.Configuration(languageModel: paths.model, vocabulary: vocab)
        readyConfigs[key] = config
        return config
      }
      if !isCompiling && !failedKeys.contains(key) {
        isCompiling = true
        activeCompileKey = key
        shouldCompile = true
      }
      return nil
    }

    if let ready = ready { return ready }
    if shouldCompile {
      compileInBackground(locale: locale, phrases: normalized, key: key, cacheDir: cacheDir)
    }
    return nil
  }

  private func compileInBackground(locale: Locale, phrases: [String], key: String, cacheDir: URL) {
    let paths = Self.paths(in: cacheDir, key: key)
    Task.detached(priority: .utility) { [weak self] in
      guard let self = self else { return }
      var compiledConfig: SFSpeechLanguageModel.Configuration?
      var prunedKeys: [String] = []
      defer {
        self.lock.withLock {
          self.isCompiling = false
          self.activeCompileKey = nil
          prunedKeys.forEach { self.readyConfigs.removeValue(forKey: $0) }
          if let config = compiledConfig {
            self.readyConfigs[key] = config
          } else {
            self.failedKeys.insert(key)
          }
        }
      }

      let fm = FileManager.default
      let trainingURL = cacheDir.appendingPathComponent("\(key).bin")
      do {
        try fm.createDirectory(at: cacheDir, withIntermediateDirectories: true)
        let data = SFCustomLanguageModelData(locale: locale, identifier: "bridge.live-dictation", version: "1.0")
        for phrase in phrases {
          data.insert(phraseCount: SFCustomLanguageModelData.PhraseCount(phrase: phrase, count: 10))
        }
        for url in [trainingURL, paths.marker, paths.model, paths.vocab] { try? fm.removeItem(at: url) }

        try await data.export(to: trainingURL)
        defer { try? fm.removeItem(at: trainingURL) }

        let target = SFSpeechLanguageModel.Configuration(languageModel: paths.model, vocabulary: paths.vocab)
        try await SFSpeechLanguageModel.prepareCustomLanguageModel(for: trainingURL, configuration: target)

        guard fm.fileExists(atPath: paths.model.path) else { return }
        try Data("1".utf8).write(to: paths.marker, options: .atomic)

        let vocab = fm.fileExists(atPath: paths.vocab.path) ? paths.vocab : nil
        compiledConfig = SFSpeechLanguageModel.Configuration(languageModel: paths.model, vocabulary: vocab)
        prunedKeys = Self.pruneCacheDirectory(cacheDir, keepingKey: key, maxEntries: Self.maxCachedModels)
      } catch {
        for url in [paths.marker, paths.model, paths.vocab] { try? fm.removeItem(at: url) }
      }
    }
  }

  private static func cacheDirectory() -> URL? {
    FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
      .appendingPathComponent(cacheDirName, isDirectory: true)
  }

  private static func paths(in dir: URL, key: String) -> (model: URL, vocab: URL, marker: URL) {
    (dir.appendingPathComponent("\(key).lm"), dir.appendingPathComponent("\(key).vocab"), dir.appendingPathComponent("\(key).ready"))
  }

  private static func cacheKey(localeIdentifier: String, phrases: [String]) -> String {
    let payload = localeIdentifier + "\n" + phrases.joined(separator: "\n")
    return SHA256.hash(data: Data(payload.utf8)).prefix(16).map { String(format: "%02x", $0) }.joined()
  }

  private static func pruneCacheDirectory(_ dir: URL, keepingKey: String, maxEntries: Int) -> [String] {
    let fm = FileManager.default
    guard let urls = try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.contentModificationDateKey], options: [.skipsHiddenFiles]) else { return [] }
    let markers = urls.filter { $0.pathExtension == "ready" }
    guard markers.count > maxEntries else { return [] }
    let sorted = markers.sorted {
      let l = (try? $0.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
      let r = (try? $1.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
      return l > r
    }
    return sorted.dropFirst(maxEntries).compactMap { marker in
      let staleKey = marker.deletingPathExtension().lastPathComponent
      guard staleKey != keepingKey else { return nil }
      let stale = paths(in: dir, key: staleKey)
      [stale.marker, stale.model, stale.vocab].forEach { try? fm.removeItem(at: $0) }
      return staleKey
    }
  }
}

public final class BridgeLiveDictationModule: Module {
  private static let maxSegmentsPerEvent = 200
  private static let maxAlternativesPerSegment = 4

  private let audioEngine = AVAudioEngine()
  private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
  private var recognitionTask: SFSpeechRecognitionTask?
  private var recognizer: SFSpeechRecognizer?
  private var latestTranscript: String = ""
  private var latestSegments: [TranscriptSegmentPayload] = []
  private var isRunning: Bool = false
  private var tapInstalled: Bool = false
  private var audioSessionActive: Bool = false
  private var sessionId: UInt64 = 0
  private var customLMCacheStorage: AnyObject?

  public func definition() -> ModuleDefinition {
    Name("BridgeLiveDictation")
    Events("onListening", "onTranscript", "onLevel", "onEnd", "onError")

    Function("isAvailable") { () -> Bool in
      guard let rec = SFSpeechRecognizer(locale: Locale.current) ?? SFSpeechRecognizer(locale: Locale(identifier: "en-US")) else {
        return false
      }
      return rec.isAvailable
    }

    AsyncFunction("start") { (options: [String: Any]?, promise: Promise) in
      let startOptions = DictationStartOptions.parse(options)
      DispatchQueue.main.async {
        self.sessionId &+= 1
        let activeSessionId = self.sessionId
        self.finishRecognition(emitEnd: false, errorCode: nil)

        self.requestPermissions { granted in
          DispatchQueue.main.async {
            guard self.sessionId == activeSessionId else {
              promise.resolve(nil)
              return
            }
            guard granted else {
              self.sendEvent("onError", ["code": "permission-denied"])
              promise.resolve(nil)
              return
            }
            self.beginRecognition(options: startOptions, activeSessionId: activeSessionId)
            promise.resolve(nil)
          }
        }
      }
    }

    AsyncFunction("stop") { (promise: Promise) in self.terminateSession(emitEnd: true, promise: promise) }
    AsyncFunction("cancel") { (promise: Promise) in self.terminateSession(emitEnd: false, promise: promise) }
    OnDestroy { self.terminateSession(emitEnd: false) }
  }

  private func terminateSession(emitEnd: Bool, promise: Promise? = nil) {
    DispatchQueue.main.async {
      self.sessionId &+= 1
      self.finishRecognition(emitEnd: emitEnd, errorCode: nil)
      promise?.resolve(nil)
    }
  }

  @available(iOS 17.0, *)
  private func customLMCache() -> CustomLanguageModelCache {
    if let existing = customLMCacheStorage as? CustomLanguageModelCache { return existing }
    let created = CustomLanguageModelCache()
    customLMCacheStorage = created
    return created
  }

  private func requestPermissions(completion: @escaping (Bool) -> Void) {
    SFSpeechRecognizer.requestAuthorization { authStatus in
      guard authStatus == .authorized else {
        completion(false)
        return
      }
      AVAudioSession.sharedInstance().requestRecordPermission { micGranted in
        completion(micGranted)
      }
    }
  }

  private func beginRecognition(options: DictationStartOptions, activeSessionId: UInt64) {
    guard self.sessionId == activeSessionId else { return }

    let locale = options.localeId.map(Locale.init(identifier:)) ?? Locale.current
    guard let rec = SFSpeechRecognizer(locale: locale) ?? SFSpeechRecognizer(locale: Locale(identifier: "en-US")),
          rec.isAvailable else {
      sendEvent("onError", ["code": "unsupported"])
      return
    }
    recognizer = rec
    latestTranscript = ""
    latestSegments = []

    let audioSession = AVAudioSession.sharedInstance()
    do {
      try audioSession.setCategory(.record, mode: .measurement, options: .duckOthers)
      try audioSession.setActive(true, options: .notifyOthersOnDeactivation)
      audioSessionActive = true
    } catch {
      sendEvent("onError", ["code": "audio-capture"])
      return
    }

    let request = SFSpeechAudioBufferRecognitionRequest()
    request.shouldReportPartialResults = true
    request.taskHint = .dictation
    if #available(iOS 16.0, *) {
      request.addsPunctuation = true
    }
    if !options.contextualStrings.isEmpty {
      request.contextualStrings = options.contextualStrings
    }
    if #available(iOS 17.0, *), rec.supportsOnDeviceRecognition, !options.customPhrases.isEmpty {
      if let lmConfig = customLMCache().readyConfigurationOrPrepare(locale: rec.locale, phrases: options.customPhrases) {
        request.requiresOnDeviceRecognition = true
        request.customizedLanguageModel = lmConfig
      }
    }
    recognitionRequest = request

    let inputNode = audioEngine.inputNode
    let recordingFormat = inputNode.outputFormat(forBus: 0)
    guard recordingFormat.sampleRate > 0 && recordingFormat.channelCount > 0 else {
      finishRecognition(emitEnd: false, errorCode: "audio-capture")
      return
    }

    if tapInstalled {
      inputNode.removeTap(onBus: 0)
      tapInstalled = false
    }

    var lastMeterSentAt: TimeInterval = 0
    inputNode.installTap(onBus: 0, bufferSize: 1024, format: recordingFormat) { [weak self] buffer, _ in
      // Append directly to the locally captured request — avoids concurrent reads of self.recognitionRequest.
      request.append(buffer)
      let now = CACurrentMediaTime()
      if now - lastMeterSentAt >= 0.05 {
        lastMeterSentAt = now
        let level = Self.computeLevel(buffer: buffer)
        DispatchQueue.main.async { [weak self] in
          guard let self = self, self.isRunning, self.sessionId == activeSessionId else { return }
          self.sendEvent("onLevel", ["level": level])
        }
      }
    }
    tapInstalled = true

    audioEngine.prepare()
    do {
      try audioEngine.start()
    } catch {
      finishRecognition(emitEnd: false, errorCode: "audio-capture")
      return
    }

    isRunning = true
    sendEvent("onListening", [:])

    recognitionTask = rec.recognitionTask(with: request) { [weak self] result, error in
      let transcription = result?.bestTranscription
      let transcript = transcription?.formattedString
      let segments = transcription.map(Self.extractSegments(from:))
      let isFinal = result?.isFinal ?? false
      let hasError = error != nil

      DispatchQueue.main.async { [weak self] in
        guard let self = self, self.sessionId == activeSessionId else { return }

        if let text = transcript {
          let currentSegments = segments ?? []
          self.latestTranscript = text
          self.latestSegments = currentSegments
          self.sendEvent("onTranscript", [
            "finalized": isFinal ? text : "",
            "interim": isFinal ? "" : text,
            "segments": currentSegments.map { $0.toDictionary() },
          ])
        }

        if hasError || isFinal {
          guard self.isRunning else { return }
          if hasError && self.latestTranscript.isEmpty {
            self.finishRecognition(emitEnd: false, errorCode: "audio-capture")
          } else {
            self.finishRecognition(emitEnd: true, errorCode: nil)
          }
        }
      }
    }
  }

  private func finishRecognition(emitEnd: Bool, errorCode: String?) {
    isRunning = false
    let finalCopy = latestTranscript
    let finalSegments = latestSegments
    latestTranscript = ""
    latestSegments = []

    if audioEngine.isRunning { audioEngine.stop() }
    if tapInstalled {
      audioEngine.inputNode.removeTap(onBus: 0)
      tapInstalled = false
    }
    audioEngine.reset()
    recognitionRequest?.endAudio()
    recognitionRequest = nil
    recognitionTask?.cancel()
    recognitionTask = nil

    if audioSessionActive {
      audioSessionActive = false
      try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    if let code = errorCode {
      sendEvent("onError", ["code": code])
    } else if emitEnd {
      sendEvent("onEnd", ["finalized": finalCopy, "segments": finalSegments.map { $0.toDictionary() }])
    }
  }

  private static func extractSegments(from transcription: SFTranscription) -> [TranscriptSegmentPayload] {
    var out: [TranscriptSegmentPayload] = []
    out.reserveCapacity(min(transcription.segments.count, maxSegmentsPerEvent))
    for seg in transcription.segments {
      let substring = seg.substring.trimmingCharacters(in: .whitespacesAndNewlines)
      var alternatives: [String] = []
      for alt in seg.alternativeSubstrings {
        let trimmed = alt.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty && !alternatives.contains(trimmed) {
          alternatives.append(trimmed)
          if alternatives.count >= maxAlternativesPerSegment { break }
        }
      }
      guard !substring.isEmpty || !alternatives.isEmpty else { continue }
      out.append(TranscriptSegmentPayload(substring: substring, alternatives: alternatives, confidence: Double(seg.confidence)))
      if out.count >= maxSegmentsPerEvent { break }
    }
    return out
  }

  private static func computeLevel(buffer: AVAudioPCMBuffer) -> Double {
    guard let channelData = buffer.floatChannelData?[0] else { return 0.14 }
    let frameLength = Int(buffer.frameLength)
    if frameLength == 0 { return 0.14 }
    var sumSq: Float = 0
    for i in 0..<frameLength {
      let s = channelData[i]
      sumSq += s * s
    }
    let rms = sqrt(sumSq / Float(frameLength))
    let normalized = max(0.0, min(1.0, (Double(rms) - 0.012) / 0.18))
    return pow(normalized, 0.72)
  }
}
