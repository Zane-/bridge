Pod::Spec.new do |s|
  s.name           = 'BridgeLiveDictation'
  s.version        = '1.0.0'
  s.summary        = 'Native iOS live speech dictation and microphone RMS metering for Bridge'
  s.description    = 'Streams live SFSpeechRecognizer interim and final transcripts plus AVAudioEngine vocal RMS levels.'
  s.author         = 'Bridge'
  s.homepage       = 'https://github.com/Zane-/bridge'
  s.platforms      = { :ios => '15.1' }
  s.source         = { :git => '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'
  s.frameworks = 'AVFoundation', 'Speech'

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
  }

  s.source_files = "**/*.{h,m,mm,swift,hpp,cpp}"
end
