import AVFoundation
import ExpoModulesCore
import Speech

public final class BridgeLiveDictationModule: Module {
  private let audioEngine = AVAudioEngine()
  private var recognitionRequest: SFSpeechAudioBufferRecognitionRequest?
  private var recognitionTask: SFSpeechRecognitionTask?
  private var recognizer: SFSpeechRecognizer?
  private var latestTranscript: String = ""
  private var isRunning: Bool = false
  private var tapInstalled: Bool = false
  private var audioSessionActive: Bool = false
  private var sessionId: UInt64 = 0

  public func definition() -> ModuleDefinition {
    Name("BridgeLiveDictation")

    Events("onListening", "onTranscript", "onLevel", "onEnd", "onError")

    Function("isAvailable") { () -> Bool in
      guard let rec = SFSpeechRecognizer(locale: Locale.current) ?? SFSpeechRecognizer(locale: Locale(identifier: "en-US")) else {
        return false
      }
      return rec.isAvailable
    }

    AsyncFunction("start") { (localeId: String?, promise: Promise) in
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
            self.beginRecognition(localeId: localeId, activeSessionId: activeSessionId)
            promise.resolve(nil)
          }
        }
      }
    }

    AsyncFunction("stop") { (promise: Promise) in
      DispatchQueue.main.async {
        self.sessionId &+= 1
        self.finishRecognition(emitEnd: true, errorCode: nil)
        promise.resolve(nil)
      }
    }

    AsyncFunction("cancel") { (promise: Promise) in
      DispatchQueue.main.async {
        self.sessionId &+= 1
        self.finishRecognition(emitEnd: false, errorCode: nil)
        promise.resolve(nil)
      }
    }

    OnDestroy {
      DispatchQueue.main.async {
        self.sessionId &+= 1
        self.finishRecognition(emitEnd: false, errorCode: nil)
      }
    }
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

  private func beginRecognition(localeId: String?, activeSessionId: UInt64) {
    guard self.sessionId == activeSessionId else { return }

    let locale = localeId.map(Locale.init(identifier:)) ?? Locale.current
    guard let rec = SFSpeechRecognizer(locale: locale) ?? SFSpeechRecognizer(locale: Locale(identifier: "en-US")),
          rec.isAvailable else {
      sendEvent("onError", ["code": "unsupported"])
      return
    }
    recognizer = rec
    latestTranscript = ""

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
      let transcript = result?.bestTranscription.formattedString
      let isFinal = result?.isFinal ?? false
      let hasError = error != nil

      DispatchQueue.main.async { [weak self] in
        guard let self = self, self.sessionId == activeSessionId else { return }

        if let text = transcript {
          self.latestTranscript = text
          if isFinal {
            self.sendEvent("onTranscript", ["finalized": text, "interim": ""])
          } else {
            self.sendEvent("onTranscript", ["finalized": "", "interim": text])
          }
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
    let wasRunning = isRunning
    isRunning = false
    let finalCopy = latestTranscript

    if audioEngine.isRunning {
      audioEngine.stop()
    }
    if tapInstalled {
      audioEngine.inputNode.removeTap(onBus: 0)
      tapInstalled = false
    }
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
    } else if emitEnd && wasRunning {
      sendEvent("onEnd", ["finalized": finalCopy])
    }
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
