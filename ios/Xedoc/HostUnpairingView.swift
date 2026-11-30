import SwiftUI

struct HostUnpairingView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var hosts = HostDevicePairing.hosts
    @State private var candidate: DiscoveredHost?
    @State private var removing = false
    @State private var message: String?

    var body: some View {
        NavigationStack {
            List(hosts) { host in
                HStack {
                    VStack(alignment: .leading) {
                        Text(host.url.host ?? host.hostname)
                        Text(host.url.absoluteString).font(.caption).foregroundStyle(.secondary)
                        Text(host.route.label).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Unpair host", systemImage: "trash", role: .destructive) { candidate = host }
                        .labelStyle(.iconOnly)
                }
            }
            .overlay {
                if removing { ProgressView("Unpairing host…").padding().background(.regularMaterial) }
                else if hosts.isEmpty { ContentUnavailableView("No paired hosts", systemImage: "desktopcomputer") }
            }
            .disabled(removing)
            .navigationTitle("Manage pairings")
            .toolbar { Button("Done") { dismiss() }.disabled(removing) }
            .confirmationDialog("Unpair this host?", isPresented: Binding(
                get: { candidate != nil }, set: { if !$0 { candidate = nil } }
            ), titleVisibility: .visible, presenting: candidate) { host in
                Button("Unpair host", role: .destructive) { remove(host) }
            } message: { host in
                Text("Remove all Direct and Bridge pairings for \(host.url.host ?? host.hostname) and its saved website data. Remote access is revoked when the host is reachable.")
            }
            .alert("Pairing removal", isPresented: Binding(
                get: { message != nil }, set: { if !$0 { message = nil } }
            )) { Button("OK", role: .cancel) {} } message: { Text(message ?? "") }
            .interactiveDismissDisabled(removing)
        }
    }

    private func remove(_ host: DiscoveredHost) {
        removing = true
        Task {
            defer { removing = false; hosts = HostDevicePairing.hosts }
            do {
                if try await !HostDevicePairing.unpair(host) {
                    message = "Removed from this device. The host could not confirm remote revocation; remove this device on that host before relying on revocation."
                }
            } catch {
                message = error.localizedDescription
            }
        }
    }
}
