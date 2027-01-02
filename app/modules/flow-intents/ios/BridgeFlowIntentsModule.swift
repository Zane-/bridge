import ExpoModulesCore
import Foundation

public final class BridgeFlowIntentsModule: Module {
  public func definition() -> ModuleDefinition {
    Name("BridgeFlowIntents")

    Function("isSupported") { () -> Bool in
      #if canImport(AppIntents)
      if #available(iOS 16.0, *) {
        return true
      }
      #endif
      return false
    }

    AsyncFunction("syncFlows") { (flowsJson: String) -> Int in
      let count = try BridgeFlowIntentsStore.saveCatalog(fromJson: flowsJson)
      BridgeFlowIntentsStore.refreshAppShortcuts()
      return count
    }

    Function("consumePendingLaunchUrl") { () -> String? in
      return BridgeFlowIntentsStore.consumePendingLaunchUrl()
    }
  }
}
