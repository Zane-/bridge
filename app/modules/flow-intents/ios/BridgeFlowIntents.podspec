Pod::Spec.new do |s|
  s.name           = 'BridgeFlowIntents'
  s.version        = '1.0.0'
  s.summary        = 'Native iOS AppIntents and Siri/Shortcuts integration for Bridge Flows'
  s.description    = 'Exposes synced Bridge Flows to Apple Shortcuts, Siri, Spotlight, and Action Button via AppIntents.'
  s.author         = 'Bridge'
  s.homepage       = 'https://github.com/Zane-/bridge'
  s.platforms      = { :ios => '15.1' }
  s.source         = { :git => '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'
  s.weak_frameworks = 'AppIntents'

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
  }

  s.source_files = "**/*.{h,m,mm,swift,hpp,cpp}"
end
