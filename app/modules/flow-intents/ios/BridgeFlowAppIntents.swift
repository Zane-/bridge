import Foundation
#if canImport(UIKit)
import UIKit
#endif
#if canImport(AppIntents)
import AppIntents
#endif

public struct BridgeFlowIntentCatalogRecord: Codable, Hashable, Sendable {
  public let id: String
  public let name: String
  public let description: String?
  public let projectSlug: String?
  public let triggerKind: String?

  public init(
    id: String,
    name: String,
    description: String? = nil,
    projectSlug: String? = nil,
    triggerKind: String? = nil
  ) {
    self.id = id
    self.name = name
    self.description = description
    self.projectSlug = projectSlug
    self.triggerKind = triggerKind
  }

  public var displaySubtitle: String {
    let trimmedProject = (projectSlug ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    let trimmedDescription = (description ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    if !trimmedProject.isEmpty && !trimmedDescription.isEmpty {
      return "\(trimmedProject) · \(trimmedDescription)"
    }
    if !trimmedProject.isEmpty {
      return trimmedProject
    }
    return trimmedDescription
  }
}

public enum BridgeFlowIntentsStore {
  public static let catalogDefaultsKey = "bridge.flow_intents.catalog.v1"
  public static let pendingLaunchUrlKey = "bridge.flow_intents.pending_launch_url.v1"

  private static let lock = NSLock()

  public static func loadCatalog() -> [BridgeFlowIntentCatalogRecord] {
    lock.lock()
    defer { lock.unlock() }

    guard let raw = UserDefaults.standard.string(forKey: catalogDefaultsKey),
          let data = raw.data(using: .utf8),
          let decoded = try? JSONDecoder().decode([BridgeFlowIntentCatalogRecord].self, from: data) else {
      return []
    }
    return decoded
  }

  public static func saveCatalog(fromJson flowsJson: String) throws -> Int {
    let trimmed = flowsJson.trimmingCharacters(in: .whitespacesAndNewlines)
    let decoded: [BridgeFlowIntentCatalogRecord]
    if trimmed.isEmpty {
      decoded = []
    } else {
      guard let data = trimmed.data(using: .utf8) else {
        return 0
      }
      decoded = try JSONDecoder().decode([BridgeFlowIntentCatalogRecord].self, from: data)
    }

    var seen = Set<String>()
    var cleaned: [BridgeFlowIntentCatalogRecord] = []
    cleaned.reserveCapacity(decoded.count)

    for item in decoded {
      let id = item.id.trimmingCharacters(in: .whitespacesAndNewlines)
      let name = item.name.trimmingCharacters(in: .whitespacesAndNewlines)
      guard !id.isEmpty, !name.isEmpty, !seen.contains(id) else { continue }
      seen.insert(id)
      cleaned.append(
        BridgeFlowIntentCatalogRecord(
          id: id,
          name: name,
          description: item.description?.trimmingCharacters(in: .whitespacesAndNewlines),
          projectSlug: item.projectSlug?.trimmingCharacters(in: .whitespacesAndNewlines),
          triggerKind: item.triggerKind?.trimmingCharacters(in: .whitespacesAndNewlines)
        )
      )
    }

    let encodedData = try JSONEncoder().encode(cleaned)
    let encodedJson = String(data: encodedData, encoding: .utf8) ?? "[]"

    lock.lock()
    UserDefaults.standard.set(encodedJson, forKey: catalogDefaultsKey)
    lock.unlock()

    return cleaned.count
  }

  public static func stashPendingLaunchUrl(_ urlString: String) {
    let trimmed = urlString.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return }
    lock.lock()
    UserDefaults.standard.set(trimmed, forKey: pendingLaunchUrlKey)
    lock.unlock()
  }

  public static func consumePendingLaunchUrl() -> String? {
    lock.lock()
    defer { lock.unlock() }
    guard let pending = UserDefaults.standard.string(forKey: pendingLaunchUrlKey) else {
      return nil
    }
    UserDefaults.standard.removeObject(forKey: pendingLaunchUrlKey)
    let trimmed = pending.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? nil : trimmed
  }

  public static func buildCanonicalRunUrl(
    flowId: String,
    projectSlug: String?,
    dryRun: Bool,
    note: String?,
    source: String = "shortcut"
  ) -> String {
    let pathSegmentAllowed = CharacterSet.urlPathAllowed.subtracting(CharacterSet(charactersIn: "/"))
    let encodedId = flowId.addingPercentEncoding(withAllowedCharacters: pathSegmentAllowed) ?? flowId
    var components = URLComponents()
    components.scheme = "bridge"
    components.host = "flows"
    components.percentEncodedPath = "/\(encodedId)/run"

    var items: [URLQueryItem] = []
    if let slug = projectSlug?.trimmingCharacters(in: .whitespacesAndNewlines), !slug.isEmpty {
      items.append(URLQueryItem(name: "project", value: slug))
    }
    items.append(URLQueryItem(name: "autoRun", value: "1"))
    items.append(URLQueryItem(name: "dryRun", value: dryRun ? "1" : "0"))
    items.append(URLQueryItem(name: "source", value: source))
    if let trimmedNote = note?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmedNote.isEmpty {
      items.append(URLQueryItem(name: "inputs", value: trimmedNote))
    }
    components.queryItems = items

    return components.string ?? "bridge://flows/\(encodedId)/run?autoRun=1&dryRun=\(dryRun ? "1" : "0")&source=\(source)"
  }

  public static func buildRouterRunUrl(
    flowId: String,
    projectSlug: String?,
    dryRun: Bool,
    note: String?,
    source: String = "shortcut"
  ) -> URL? {
    var components = URLComponents()
    components.scheme = "bridge"
    components.host = "flows"

    var items: [URLQueryItem] = [
      URLQueryItem(name: "flowId", value: flowId),
    ]
    if let slug = projectSlug?.trimmingCharacters(in: .whitespacesAndNewlines), !slug.isEmpty {
      items.append(URLQueryItem(name: "project", value: slug))
    }
    items.append(URLQueryItem(name: "autoRun", value: "1"))
    items.append(URLQueryItem(name: "dryRun", value: dryRun ? "1" : "0"))
    items.append(URLQueryItem(name: "source", value: source))
    if let trimmedNote = note?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmedNote.isEmpty {
      items.append(URLQueryItem(name: "inputs", value: trimmedNote))
    }
    components.queryItems = items

    return components.url
  }

  public static func buildOpenFlowsUrl(source: String = "shortcut") -> String {
    var components = URLComponents()
    components.scheme = "bridge"
    components.host = "flows"
    components.queryItems = [URLQueryItem(name: "source", value: source)]
    return components.string ?? "bridge://flows?source=\(source)"
  }

  public static func refreshAppShortcuts() {
    #if canImport(AppIntents)
    if #available(iOS 16.0, *) {
      BridgeFlowShortcutsProvider.updateAppShortcutParameters()
    }
    #endif
  }

  @MainActor
  public static func openInApp(_ url: URL) {
    #if canImport(UIKit)
    UIApplication.shared.open(url, options: [:], completionHandler: nil)
    #endif
  }
}

#if canImport(AppIntents)
@available(iOS 16.0, *)
public struct BridgeFlowEntity: AppEntity, Identifiable, Hashable, Sendable {
  public static let typeDisplayRepresentation: TypeDisplayRepresentation = TypeDisplayRepresentation(
    name: "Bridge Flow"
  )

  public static let defaultQuery = BridgeFlowEntityQuery()

  public let id: String
  public let name: String
  public let projectSlug: String
  public let subtitle: String

  public init(id: String, name: String, projectSlug: String = "", subtitle: String = "") {
    self.id = id
    self.name = name
    self.projectSlug = projectSlug
    self.subtitle = subtitle
  }

  public init(record: BridgeFlowIntentCatalogRecord) {
    self.id = record.id
    self.name = record.name
    self.projectSlug = record.projectSlug ?? ""
    self.subtitle = record.displaySubtitle
  }

  public var displayRepresentation: DisplayRepresentation {
    if subtitle.isEmpty {
      return DisplayRepresentation(title: "\(name)")
    }
    return DisplayRepresentation(title: "\(name)", subtitle: "\(subtitle)")
  }
}

@available(iOS 16.0, *)
public struct BridgeFlowEntityQuery: EntityStringQuery {
  public init() {}

  public func entities(for identifiers: [BridgeFlowEntity.ID]) async throws -> [BridgeFlowEntity] {
    let catalog = BridgeFlowIntentsStore.loadCatalog()
    let byId = Dictionary(uniqueKeysWithValues: catalog.map { ($0.id, $0) })
    return identifiers.compactMap { id in
      guard let record = byId[id] else { return nil }
      return BridgeFlowEntity(record: record)
    }
  }

  public func entities(matching string: String) async throws -> [BridgeFlowEntity] {
    let query = string.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let catalog = BridgeFlowIntentsStore.loadCatalog()
    if query.isEmpty {
      return catalog.map(BridgeFlowEntity.init(record:))
    }
    return catalog
      .filter { record in
        record.name.lowercased().contains(query)
          || record.id.lowercased().contains(query)
          || (record.projectSlug?.lowercased().contains(query) ?? false)
          || (record.description?.lowercased().contains(query) ?? false)
      }
      .map(BridgeFlowEntity.init(record:))
  }

  public func suggestedEntities() async throws -> [BridgeFlowEntity] {
    return BridgeFlowIntentsStore.loadCatalog().map(BridgeFlowEntity.init(record:))
  }
}

@available(iOS 16.0, *)
public struct RunBridgeFlowIntent: AppIntent {
  public static let title: LocalizedStringResource = "Run Bridge Flow"
  public static let description = IntentDescription(
    "Runs a Bridge Flow directly from Siri, Shortcuts, Spotlight, or the Action Button."
  )
  public static let openAppWhenRun: Bool = true

  @Parameter(title: "Flow", description: "The Bridge Flow to run.")
  public var flow: BridgeFlowEntity

  @Parameter(title: "Dry Run", description: "Simulate the flow without side effects.", default: false)
  public var dryRun: Bool

  @Parameter(title: "Prompt / Note", description: "Optional prompt or note passed to the flow.")
  public var note: String?

  public static var parameterSummary: some ParameterSummary {
    Summary("Run \(\.$flow)") {
      \.$dryRun
      \.$note
    }
  }

  public init() {}

  public init(flow: BridgeFlowEntity, dryRun: Bool = false, note: String? = nil) {
    self.flow = flow
    self.dryRun = dryRun
    self.note = note
  }

  public func perform() async throws -> some IntentResult & ProvidesDialog {
    let projectSlug = flow.projectSlug.isEmpty ? nil : flow.projectSlug
    let canonicalUrl = BridgeFlowIntentsStore.buildCanonicalRunUrl(
      flowId: flow.id,
      projectSlug: projectSlug,
      dryRun: dryRun,
      note: note,
      source: "shortcut"
    )
    BridgeFlowIntentsStore.stashPendingLaunchUrl(canonicalUrl)

    if let routerUrl = BridgeFlowIntentsStore.buildRouterRunUrl(
      flowId: flow.id,
      projectSlug: projectSlug,
      dryRun: dryRun,
      note: note,
      source: "shortcut"
    ) {
      await BridgeFlowIntentsStore.openInApp(routerUrl)
    }

    let message = dryRun ? "Dry running \(flow.name) in Bridge" : "Running \(flow.name) in Bridge"
    return .result(dialog: IntentDialog(stringLiteral: message))
  }
}

@available(iOS 16.0, *)
public struct OpenBridgeFlowsIntent: AppIntent {
  public static let title: LocalizedStringResource = "Open Bridge Flows"
  public static let description = IntentDescription("Opens the Flows tab in Bridge.")
  public static let openAppWhenRun: Bool = true

  public init() {}

  public func perform() async throws -> some IntentResult & ProvidesDialog {
    let openUrlString = BridgeFlowIntentsStore.buildOpenFlowsUrl(source: "shortcut")
    BridgeFlowIntentsStore.stashPendingLaunchUrl(openUrlString)
    if let url = URL(string: openUrlString) {
      await BridgeFlowIntentsStore.openInApp(url)
    }
    return .result(dialog: "Opening Flows in Bridge")
  }
}

@available(iOS 16.0, *)
public struct BridgeFlowShortcutsProvider: AppShortcutsProvider {
  public static var appShortcuts: [AppShortcut] {
    AppShortcut(
      intent: RunBridgeFlowIntent(),
      phrases: [
        "Run \(\.$flow) in \(.applicationName)",
        "Trigger \(\.$flow) in \(.applicationName)",
      ],
      shortTitle: "Run Flow",
      systemImageName: "arrow.triangle.branch"
    )
    AppShortcut(
      intent: OpenBridgeFlowsIntent(),
      phrases: [
        "Open Flows in \(.applicationName)",
        "Show Flows in \(.applicationName)",
      ],
      shortTitle: "Open Flows",
      systemImageName: "bolt.horizontal.circle"
    )
  }
}
#endif
