import Foundation
import Security
import SopranoKit

/// Paired sessions in the Keychain (supports multiple computers while migrating single-host
/// installations transparently), readable after first unlock and never synced to other devices.
struct KeychainSessionStore: SessionStore {
    private let service = "com.soprano.mobile.session"
    private let legacyAccount = "paired-session"
    private let multiAccount = "paired-sessions-v2"

    private struct StoredBundle: Codable {
        var sessions: [PairedSession]
        var activeID: String?
    }

    private func query(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    private func readData(account: String) -> Data? {
        var request = query(account: account)
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: AnyObject?
        guard SecItemCopyMatching(request as CFDictionary, &result) == errSecSuccess else { return nil }
        return result as? Data
    }

    private func writeData(_ data: Data?, account: String) {
        SecItemDelete(query(account: account) as CFDictionary)
        guard let data else { return }
        var item = query(account: account)
        item[kSecValueData as String] = data
        item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(item as CFDictionary, nil)
    }

    private func loadBundle() -> StoredBundle {
        if let data = readData(account: multiAccount),
            let bundle = try? JSONDecoder().decode(StoredBundle.self, from: data)
        {
            return bundle
        }
        if let legacyData = readData(account: legacyAccount),
            let single = try? JSONDecoder().decode(PairedSession.self, from: legacyData)
        {
            return StoredBundle(sessions: [single], activeID: single.id)
        }
        return StoredBundle(sessions: [], activeID: nil)
    }

    func load() -> PairedSession? {
        let bundle = loadBundle()
        if let activeID = bundle.activeID, let match = bundle.sessions.first(where: { $0.id == activeID }) {
            return match
        }
        return bundle.sessions.first
    }

    func save(_ session: PairedSession?) {
        var bundle = loadBundle()
        if let session {
            if let index = bundle.sessions.firstIndex(where: { $0.id == session.id }) {
                bundle.sessions[index] = session
            } else {
                bundle.sessions.append(session)
            }
            bundle.activeID = session.id
        } else {
            bundle.sessions.removeAll()
            bundle.activeID = nil
        }
        saveAll(bundle.sessions, activeID: bundle.activeID)
    }

    func loadAll() -> [PairedSession] {
        loadBundle().sessions
    }

    func saveAll(_ sessions: [PairedSession], activeID: String?) {
        if sessions.isEmpty {
            writeData(nil, account: multiAccount)
            writeData(nil, account: legacyAccount)
            return
        }
        let resolvedActive = activeID.flatMap { id in sessions.first { $0.id == id }?.id } ?? sessions.first?.id
        let bundle = StoredBundle(sessions: sessions, activeID: resolvedActive)
        writeData(try? JSONEncoder().encode(bundle), account: multiAccount)
        writeData(nil, account: legacyAccount)
    }
}
