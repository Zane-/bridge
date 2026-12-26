Pod::Spec.new do |s|
  s.name           = 'BridgeSandboxedHtml'
  s.version        = '1.0.0'
  s.summary        = 'Offline sandboxed WKWebView for rendering Bridge HTML visual replies and mockups'
  s.description    = 'Renders self-contained HTML mockups using a non-persistent WKWebView with strict content-blocking rules and navigation lockdown.'
  s.author         = 'Bridge'
  s.homepage       = 'https://github.com/Zane-/bridge'
  s.platforms      = { :ios => '15.1' }
  s.source         = { :git => '' }
  s.static_framework = true

  s.frameworks = 'WebKit'
  s.dependency 'ExpoModulesCore'

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
  }

  s.source_files = "**/*.{h,m,mm,swift,hpp,cpp}"
end
