import SwiftUI
import UniformTypeIdentifiers
import Security

private typealias Object = [String: Any]
private enum Vault {
    static let query: Object = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "Symbiote",
        kSecAttrAccount as String: "paired-client"
    ]
    static func load() -> Object? {
        var q = query
        q[kSecReturnData as String] = true
        var value: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &value) == errSecSuccess,
              let data = value as? Data else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? Object
    }
    static func save(_ credential: Object?) -> Bool {
        SecItemDelete(query as CFDictionary)
        guard let credential else { return true }
        var item = query
        item[kSecValueData as String] = try? JSONSerialization.data(withJSONObject: credential)
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
    }
}

private final class Direct: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

@MainActor private final class Client: ObservableObject {
    @Published var view: Object = [:]
    @Published var warning = ""
    private var epoch = 0
    private var foreground = false
    private var session: URLSession?
    private var polling: Task<Void, Never>?
    private let direct = Direct()

    func resume() {
        guard !foreground else { return }
        foreground = true
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.urlCache = nil
        config.timeoutIntervalForResource = 7
        session = URLSession(configuration: config, delegate: direct, delegateQueue: nil)
        act("resume", ["credential": Vault.load() ?? [:],
                       "session": UserDefaults.standard.string(forKey: "session") ?? ""])
        polling = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(750)) } catch { return }
                self?.act("tick")
                self?.act("file_tick")
            }
        }
    }
    func suspend() {
        guard foreground else { return }
        polling?.cancel()
        epoch += 1
        foreground = false
        session?.invalidateAndCancel()
        // A best-effort disable has its own connection. Expiry covers OS freezes.
        session = URLSession(configuration: .ephemeral, delegate: direct, delegateQueue: nil)
        act("suspend")
        session?.finishTasksAndInvalidate()
        session = nil
        view = [:]
    }
    func act(_ op: String, _ fields: Object = [:]) {
        guard foreground || op == "suspend" else { return }
        var input = fields
        input["op"] = op
        guard let bytes = try? JSONSerialization.data(withJSONObject: input),
              let raw = String(decoding: bytes, as: UTF8.self).withCString({ sym_step($0) }) else { return }
        defer { sym_free(raw) }
        guard let output = try? JSONSerialization.jsonObject(with: Data(String(cString: raw).utf8)) as? Object else { return }
        if output["forget"] as? Bool == true {
            _ = Vault.save(nil)
            warning = "Device revoked or expired."
        }
        if let auth = output["save"] as? Object, !Vault.save(auth) {
            warning = "Could not save pairing in Keychain."
        }
        if output["error"] as? Bool == true { warning = "Unavailable. Check your connection and grants." }
        if foreground {
            view = output
            UserDefaults.standard.set(output["session"] as? String, forKey: "session")
        }
        if let req = output["request"] as? Object, let session {
            send(req, session, epoch)
        }
    }
    private func send(_ req: Object, _ session: URLSession, _ current: Int) {
        guard let address = req["url"] as? String, let url = URL(string: address), url.scheme == "https" else { return }
        var request = URLRequest(url: url)
        if let token = req["token"] as? String { request.setValue("Bearer "+token, forHTTPHeaderField: "Authorization") }
        if let revision = req["revision"] as? String { request.setValue(revision, forHTTPHeaderField: "X-Symbiote-Revision") }
        if let body = req["body"], !(body is NSNull) {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = (body as? String)?.data(using: .utf8) ?? (try? JSONSerialization.data(withJSONObject: body))
        }
        session.dataTask(with: request) { data, response, _ in
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            let text = data.flatMap { $0.count <= 262144 ? String(data: $0, encoding: .utf8) : nil }
            Task { @MainActor in
                guard self.epoch == current, self.foreground else { return }
                self.act("reply", ["kind": req["kind"]!, "id": req["id"]!, "status": status, "data": text ?? ""])
            }
        }.resume()
    }
    func offer(_ result: Result<URL, Error>) {
        guard foreground, let file = try? result.get(), file.startAccessingSecurityScopedResource() else { return }
        defer { file.stopAccessingSecurityScopedResource() }
        do {
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            let bytes = try handle.read(upToCount: 8193) ?? Data()
            guard bytes.count <= 8192, let text = String(data: bytes, encoding: .utf8) else {
                warning = "Select a UTF-8 text file up to 8 KiB."
                return
            }
            act("file", ["text": text])
        } catch { warning = "File unavailable." }
    }
}

@main struct Symbiote: App {
    @Environment(\.scenePhase) private var phase
    @StateObject private var client = Client()
    @State private var origin = ""
    @State private var segment = ""
    @State private var message = ""
    @State private var picking = false
    @State private var consent = false

    var body: some Scene {
        WindowGroup {
            NavigationStack {
                Form {
                    if let id = client.view["client"] as? String {
                        Section(client.view["actor"] as? String ?? "") {
                            Text("phone-"+id).font(.caption.monospaced()).textSelection(.enabled)
                            if client.view["sharing"] as? Bool == true {
                                Button("Stop sharing file", role: .destructive) { client.act("disable") }
                            } else { Button("Offer one text file") { consent = true } }
                        }
                        if client.view["session"] is String { chat } else { sessions }
                    } else {
                        TextField("HTTPS gateway origin", text: $origin).autocorrectionDisabled()
                        TextField("Segment", text: $segment).autocorrectionDisabled()
                        Button("Pair iPhone") {
                            client.act("pair", ["label": "iOS", "origin": origin, "segment": segment])
                        }
                        if let code = client.view["code"] as? String, !code.isEmpty {
                            Text("Confirm in your signed-in browser\n"+code).monospaced()
                        }
                    }
                    if !client.warning.isEmpty {
                        Button(client.warning) { client.warning = "" }.foregroundStyle(.red)
                    }
                }
                .navigationTitle("Symbiote")
                .confirmationDialog("Offer file once to your other paired client through the gateway while this app is open?", isPresented: $consent, titleVisibility: .visible) {
                    Button("Choose UTF-8 text up to 8 KiB") { picking = true }
                }
                .fileImporter(isPresented: $picking, allowedContentTypes: [.plainText], onCompletion: client.offer)
            }
        }.onChange(of: phase, initial: true) { _, phase in
            if phase == .active { client.resume() } else { message = ""; client.suspend() }
        }
    }
    @ViewBuilder private var sessions: some View {
        let rows = client.view["sessions"] as? [Object] ?? []
        Section("Resume session") {
            if rows.isEmpty { Text("Open a session from your paired terminal.") }
            ForEach(rows.indices, id: \.self) { i in
                let row = rows[i]
                if let key = row["session"] as? String {
                    Button { client.act("open", ["session":key]) } label: {
                        VStack(alignment: .leading) {
                            Text([row["worker"],row["profile"]].compactMap { $0 as? String }.joined(separator: " / "))
                            Text(key).font(.caption.monospaced())
                        }
                    }
                }
            }
        }
    }
    @ViewBuilder private var chat: some View {
        Button("All sessions") { message = ""; client.act("back") }
        Section(client.view["target"] as? String ?? "") {
            Text(client.view["transcript"] as? String ?? "").textSelection(.enabled)
        }
        if let p = client.view["review"] as? Object, let call = p["call"] as? String {
            Section("Review this action") {
                Text(["tool","limits","detail","arguments","revision","policy"].compactMap { p[$0] as? String }.joined(separator:"\n")).font(.body.monospaced())
                if let expires = p["expires"] as? Double { Text(Date(timeIntervalSince1970: expires/1000), style: .time) }
                Button((p["policy"] as? String) == "command-task" ? "Approve for this task" : "Approve once") { client.act("decide",["call":call,"approve":true]) }
                Button("Deny", role:.destructive) { client.act("decide",["call":call,"approve":false]) }
            }
        }
        if client.view["active"] as? Bool == true {
            Button("Cancel run",role:.destructive) { client.act("cancel") }
        } else {
            TextField("Message", text:$message)
            Button("Send") { client.act("send",["text":message]); message="" }
        }
    }
}
