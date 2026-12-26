import ExpoModulesCore
import UIKit
import WebKit

private let blockAllNetworkRuleJson = """
[
  {
    "trigger": {
      "url-filter": "^(https?|wss?|ftp|file):\\\\/\\\\/.*"
    },
    "action": {
      "type": "block"
    }
  }
]
"""

public final class BridgeSandboxedHtmlModule: Module {
  public func definition() -> ModuleDefinition {
    Name("BridgeSandboxedHtml")

    View(BridgeSandboxedHtmlNativeView.self) {
      Prop("html") { (view: BridgeSandboxedHtmlNativeView, html: String) in
        view.setHtml(html)
      }
    }
  }
}

final class BridgeSandboxedHtmlNativeView: ExpoView, WKNavigationDelegate, WKUIDelegate {
  private let webView: WKWebView
  private var lastHtml: String = ""
  private var pendingHtml: String?
  private var rulesReady = false

  required init(appContext: AppContext? = nil) {
    let config = WKWebViewConfiguration()
    // Non-persistent store guarantees zero shared cookies, tokens, or disk cache.
    config.websiteDataStore = WKWebsiteDataStore.nonPersistent()
    config.allowsInlineMediaPlayback = false
    config.defaultWebpagePreferences.allowsContentJavaScript = true

    self.webView = WKWebView(frame: .zero, configuration: config)
    super.init(appContext: appContext)

    clipsToBounds = true
    backgroundColor = .clear
    webView.isOpaque = false
    webView.backgroundColor = .clear
    webView.scrollView.backgroundColor = .clear
    webView.navigationDelegate = self
    webView.uiDelegate = self
    addSubview(webView)

    WKContentRuleListStore.default().compileContentRuleList(
      forIdentifier: "BridgeSandboxedHtmlBlockAllNetwork",
      encodedContentRuleList: blockAllNetworkRuleJson
    ) { [weak self] ruleList, _ in
      DispatchQueue.main.async {
        guard let self = self else { return }
        if let ruleList = ruleList {
          self.webView.configuration.userContentController.add(ruleList)
        }
        self.rulesReady = true
        if let queued = self.pendingHtml {
          self.pendingHtml = nil
          self.loadNow(queued)
        }
      }
    }
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    webView.frame = bounds
  }

  func setHtml(_ html: String) {
    guard html != lastHtml else { return }
    lastHtml = html
    if rulesReady {
      loadNow(html)
    } else {
      pendingHtml = html
    }
  }

  private func loadNow(_ html: String) {
    // baseURL: nil forces an opaque about:blank origin with zero access to app resources.
    webView.loadHTMLString(html, baseURL: nil)
  }

  // Block every external or link navigation; allow only initial loadHTMLString (`about:blank`).
  func webView(
    _ webView: WKWebView,
    decidePolicyFor navigationAction: WKNavigationAction,
    decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
  ) {
    let urlString = navigationAction.request.url?.absoluteString ?? ""
    if navigationAction.navigationType == .other &&
      (urlString.isEmpty || urlString == "about:blank" || urlString.hasPrefix("about:srcdoc")) {
      decisionHandler(.allow)
    } else {
      decisionHandler(.cancel)
    }
  }

  // Block popups / window.open cleanly.
  func webView(
    _ webView: WKWebView,
    createWebViewWith configuration: WKWebViewConfiguration,
    for navigationAction: WKNavigationAction,
    windowFeatures: WKWindowFeatures
  ) -> WKWebView? {
    return nil
  }
}
