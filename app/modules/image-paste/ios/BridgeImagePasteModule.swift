import ExpoModulesCore
import ObjectiveC.runtime
import UIKit

private let bridgeDidPasteImageNotification = Notification.Name("BridgeDidPasteImageNotification")

public final class BridgeImagePasteModule: Module {
  private var observer: NSObjectProtocol?

  public func definition() -> ModuleDefinition {
    Name("BridgeImagePaste")

    Events("onImagePaste")

    OnCreate {
      DispatchQueue.main.async {
        UITextView.bridge_installImagePasteSwizzle()
      }
      self.observer = NotificationCenter.default.addObserver(
        forName: bridgeDidPasteImageNotification,
        object: nil,
        queue: .main
      ) { [weak self] notification in
        guard let info = notification.userInfo as? [String: String] else {
          return
        }
        self?.sendEvent("onImagePaste", info)
      }
    }

    OnDestroy {
      if let obs = self.observer {
        NotificationCenter.default.removeObserver(obs)
        self.observer = nil
      }
    }
  }
}

private var bridgeSwizzleInstalled = false

private extension UITextView {
  static func bridge_installImagePasteSwizzle() {
    guard !bridgeSwizzleInstalled else { return }
    bridgeSwizzleInstalled = true

    // Target React Native Fabric's RCTUITextView when loaded, plus UITextView fallback.
    var targets: [AnyClass] = []
    if let rctClass: AnyClass = NSClassFromString("RCTUITextView") {
      targets.append(rctClass)
    } else {
      targets.append(UITextView.self)
    }

    for cls in targets {
      bridge_swizzleSelector(
        on: cls,
        original: #selector(UIResponder.canPerformAction(_:withSender:)),
        swizzled: #selector(UITextView.bridge_canPerformAction(_:withSender:))
      )
      bridge_swizzleSelector(
        on: cls,
        original: #selector(UIResponderStandardEditActions.paste(_:)),
        swizzled: #selector(UITextView.bridge_paste(_:))
      )
    }
  }

  static func bridge_swizzleSelector(on cls: AnyClass, original: Selector, swizzled: Selector) {
    guard
      let originalMethod = class_getInstanceMethod(cls, original),
      let swizzledMethod = class_getInstanceMethod(UITextView.self, swizzled)
    else {
      return
    }

    let swizzledImp = method_getImplementation(swizzledMethod)
    let swizzledTypes = method_getTypeEncoding(swizzledMethod)

    // Ensure the swizzled selector exists directly on `cls` so exchange doesn't mutate superclasses inconsistently.
    _ = class_addMethod(cls, swizzled, swizzledImp, swizzledTypes)
    guard let targetSwizzled = class_getInstanceMethod(cls, swizzled) else {
      return
    }

    let didAddOriginal = class_addMethod(
      cls,
      original,
      method_getImplementation(targetSwizzled),
      method_getTypeEncoding(targetSwizzled)
    )
    if didAddOriginal {
      class_replaceMethod(
        cls,
        swizzled,
        method_getImplementation(originalMethod),
        method_getTypeEncoding(originalMethod)
      )
    } else {
      method_exchangeImplementations(originalMethod, targetSwizzled)
    }
  }

  @objc func bridge_canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
    if action == #selector(UIResponderStandardEditActions.paste(_:)),
       UIPasteboard.general.hasImages {
      return true
    }
    return self.bridge_canPerformAction(action, withSender: sender)
  }

  @objc func bridge_paste(_ sender: Any?) {
    let pb = UIPasteboard.general
    // Real text wins over an image. A file:// URL doesn't count: Messages puts the image's own
    // path next to the image, and it points into Messages' sandbox, so it is useless as text.
    let hasText = (pb.strings ?? []).contains { string in
      let trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
      return !trimmed.isEmpty && !trimmed.hasPrefix("file://")
    }
    if pb.hasImages, !hasText, let image = pb.image {
      DispatchQueue.global(qos: .userInitiated).async {
        let prepared = UITextView.bridge_downscaleIfNeeded(image, maxDimension: 2200)
        let timestampMs = Int(Date().timeIntervalSince1970 * 1000)
        let encoded: (Data, String, String)?
        if let png = prepared.pngData(), png.count <= 4 * 1024 * 1024 {
          encoded = (png, "image/png", "pasted-\(timestampMs).png")
        } else if let jpg = prepared.jpegData(compressionQuality: 0.86) {
          encoded = (jpg, "image/jpeg", "pasted-\(timestampMs).jpg")
        } else {
          encoded = nil
        }

        guard let (data, mimeType, filename) = encoded else { return }
        let payload: [String: String] = [
          "dataBase64": "data:\(mimeType);base64,\(data.base64EncodedString())",
          "mimeType": mimeType,
          "filename": filename,
        ]
        DispatchQueue.main.async {
          NotificationCenter.default.post(
            name: bridgeDidPasteImageNotification,
            object: nil,
            userInfo: payload
          )
        }
      }
      return
    }
    self.bridge_paste(sender)
  }

  static func bridge_downscaleIfNeeded(_ image: UIImage, maxDimension: CGFloat) -> UIImage {
    let pixelWidth = image.size.width * image.scale
    let pixelHeight = image.size.height * image.scale
    let longest = max(pixelWidth, pixelHeight)
    guard longest > maxDimension, longest > 0 else {
      return image
    }
    let ratio = maxDimension / longest
    let targetSize = CGSize(width: floor(pixelWidth * ratio), height: floor(pixelHeight * ratio))
    let format = UIGraphicsImageRendererFormat.default()
    format.scale = 1.0
    let renderer = UIGraphicsImageRenderer(size: targetSize, format: format)
    return renderer.image { _ in
      image.draw(in: CGRect(origin: .zero, size: targetSize))
    }
  }
}
