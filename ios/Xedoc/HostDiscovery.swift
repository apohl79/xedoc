import Combine
import Foundation

enum HostRoute: String, Codable {
    case direct
    case bridge

    var label: String { self == .bridge ? "Bridge" : "Direct" }
}

struct DiscoveredHost: Identifiable {
    let hostname: String
    let url: URL
    var route: HostRoute = .direct
    var pairingId: String?
    var id: String { url.absoluteString }

    var displayName: String { Self.displayName(for: hostname) }

    static func displayName(for hostname: String) -> String {
        hostname.replacingOccurrences(
            of: "^([^.]+)-[0-9]+(?=\\.|$)", with: "$1", options: .regularExpression)
    }

    static func validatedURL(_ origin: String) -> URL? {
        guard origin.count <= 512,
              origin.unicodeScalars.allSatisfy({ (33...126).contains($0.value) }),
              let components = URLComponents(string: origin),
              let host = components.host, !host.isEmpty,
              components.user == nil, components.password == nil,
              components.query == nil, components.fragment == nil,
              components.path.isEmpty || components.path == "/",
              components.port.map({ (1...65535).contains($0) }) ?? true
        else { return nil }
        if components.scheme != "https" {
            #if os(macOS)
            guard components.scheme == "http", ["127.0.0.1", "localhost", "[::1]"].contains(host.lowercased())
            else { return nil }
            #else
            return nil
            #endif
        }
        return components.url
    }
}

@MainActor
final class HostDiscovery: ObservableObject {
    @Published private(set) var hosts: [DiscoveredHost] = []
    @Published private(set) var scanning = false
    @Published private(set) var status = "Checking paired hosts…"
    private var scanTask: Task<Void, Never>?
    private var pairedTask: Task<Void, Never>?
    private var routes: [String: (host: DiscoveredHost, lastSuccess: Date, available: Bool)] = [:]
    private var generation = UUID()

    func stop() {
        generation = UUID()
        scanTask?.cancel()
        scanTask = nil
        pairedTask?.cancel()
        pairedTask = nil
        scanning = false
    }

    func scan() {
        stop()
        scanning = true
        updateHosts()
        let current = generation
        scanTask = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(15)) }
                catch { return }
                guard let self, self.generation == current else { return }
                self.updateHosts()
            }
        }
        pairedTask = Task { [weak self] in
            while !Task.isCancelled {
                await withTaskGroup(of: (String, HostAvailability).self) { group in
                    var pending = HostDevicePairing.hosts.makeIterator()
                    for _ in 0..<4 {
                        if let host = pending.next() {
                            group.addTask { (host.id, await HostDevicePairing.availableHost(host)) }
                        }
                    }
                    while let (id, result) = await group.next() {
                        guard let self, self.generation == current, !Task.isCancelled else {
                            group.cancelAll()
                            return
                        }
                        switch result {
                        case .available(let host):
                            self.routes[id] = (host, Date(), true)
                        case .unreachable:
                            self.routes[id]?.available = false
                        case .rejected:
                            self.routes.removeValue(forKey: id)
                        }
                        if let next = pending.next() {
                            group.addTask { (next.id, await HostDevicePairing.availableHost(next)) }
                        }
                    }
                }
                guard let self, self.generation == current, !Task.isCancelled else { return }
                self.scanning = false
                self.updateHosts()
                do { try await Task.sleep(for: .seconds(15)) }
                catch { return }
            }
        }
    }

    private func updateHosts() {
        let paired = Set(HostDevicePairing.hosts.map(\.id))
        let now = Date()
        routes = routes.filter { paired.contains($0.key) && now.timeIntervalSince($0.value.lastSuccess) < 90 }
        var selected: [String: (host: DiscoveredHost, rank: Int)] = [:]
        for (url, entry) in routes {
            let key = entry.host.pairingId ?? url
            let rank = (entry.available ? 2 : 0) + (entry.host.route == .direct ? 1 : 0)
            if selected[key] == nil || rank > selected[key]!.rank {
                selected[key] = (entry.host, rank)
            }
        }
        hosts = selected.values.map(\.host).sorted {
            $0.hostname.localizedStandardCompare($1.hostname) == .orderedAscending
        }
        status = scanning ? "Checking paired hosts…"
            : hosts.isEmpty ? "No paired hosts available. Pair a host to connect." : "Paired hosts available"
    }
}
