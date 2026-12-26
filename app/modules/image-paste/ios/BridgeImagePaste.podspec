Pod::Spec.new do |s|
  s.name           = 'BridgeImagePaste'
  s.version        = '1.0.0'
  s.summary        = 'Native iOS clipboard image paste support for Bridge TextInput composer'
  s.description    = 'Enables native iOS cursor-tap Paste for clipboard images in React Native multiline TextInput.'
  s.author         = 'Bridge'
  s.homepage       = 'https://github.com/Zane-/bridge'
  s.platforms      = { :ios => '15.1' }
  s.source         = { :git => '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
  }

  s.source_files = "**/*.{h,m,mm,swift,hpp,cpp}"
end
