// Symbiote's menu bar launcher and short-lived OS permission prompts.
// The daemon is the only process that owns configuration and device keys.
import AppKit
import ServiceManagement

let arguments = CommandLine.arguments
if arguments.count > 1 {
    guard arguments.count == 3 else { exit(1) }
    let action = arguments[1]
    let value = arguments[2]
    if action == "open" {
        guard let url = URL(string: value), url.scheme == "https",
              url.host == "symbiote.nexus", url.user == nil, url.password == nil,
              url.port == nil, url.path == "/", url.query == nil else { exit(1) }
        exit(NSWorkspace.shared.open(url) ? 0 : 1)
    }
    guard value.count == 8, value.allSatisfy({ $0.isHexDigit }) else { exit(1) }
    let application = NSApplication.shared
    application.setActivationPolicy(.accessory)
    application.activate()
    DispatchQueue.global().asyncAfter(deadline: .now() + 90) { exit(1) }
    switch action {
    case "trust":
        let prompt = NSAlert()
        prompt.messageText = "Allow this browser to manage Symbiote?"
        prompt.informativeText = """
        Check that Nexus shows \(value) under your own account and team. \
        This browser will be able to manage models and share selected workspaces with team members. \
        Cancel if you did not start this request.
        """
        prompt.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        prompt.addButton(withTitle: "Allow").keyEquivalent = ""
        guard prompt.runModal() == .alertSecondButtonReturn else { exit(1) }
        print("allow")
    case "folder":
        let panel = NSOpenPanel()
        panel.message = "Choose a folder to add as a workspace. Commands are disabled. Browser \(value)."
        panel.prompt = "Share read only"
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = false
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url, url.isFileURL else { exit(1) }
        print(url.path)
    default:
        exit(1)
    }
    exit(0)
}

@MainActor final class Desktop: NSObject, NSApplicationDelegate {
    private let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private var gateway: Process?
    private var lifetime: Pipe?
    private let loginItem = NSMenuItem(title: "Open at Login", action: #selector(toggleLogin), keyEquivalent: "")

    func applicationDidFinishLaunching(_ notification: Notification) {
        status.button?.image = NSImage(systemSymbolName: "point.3.connected.trianglepath.dotted",
                                       accessibilityDescription: "Symbiote")
        if status.button?.image == nil { status.button?.title = "S" }
        status.button?.toolTip = "Symbiote"
        let menu = NSMenu()
        menu.addItem(withTitle: "Open Nexus", action: #selector(openNexus), keyEquivalent: "o")
        menu.addItem(withTitle: "Restart Symbiote…", action: #selector(restart), keyEquivalent: "")
        menu.addItem(loginItem)
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit Symbiote", action: #selector(quit), keyEquivalent: "q")
        for item in menu.items { item.target = self }
        status.menu = menu
        loginItem.state = SMAppService.mainApp.status == .enabled ? .on : .off
        let event = NSAppleEventManager.shared().currentAppleEvent
        let background = event?.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
        launch(background)
    }

    private func show(_ message: String) {
        let alert = NSAlert()
        alert.messageText = "Symbiote"
        alert.informativeText = message
        NSApp.activate()
        alert.runModal()
    }

    private func launch(_ background: Bool) {
        let child = Process()
        child.executableURL = Bundle.main.executableURL!.deletingLastPathComponent().appendingPathComponent("symbioted")
        let state = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".symbiote-desktop")
        child.arguments = ["shared", "desktop", state.path]
        var env = ProcessInfo.processInfo.environment
        env.removeValue(forKey: "SYMBIOTE_NEXUS_ORIGIN")
        env["SYMBIOTE_BACKGROUND"] = background ? "1" : nil
        // The gateway exits on EOF if the menu bar app is force-quit.
        let pipe = Pipe()
        child.standardInput = pipe
        env["SYMBIOTE_DESKTOP_PIPE"] = "1"
        child.environment = env
        child.terminationHandler = { [weak self] child in
            DispatchQueue.main.async {
                guard let self, self.gateway === child else { return }
                self.gateway = nil
                self.lifetime = nil
                self.show("The chat host stopped. Choose Open Nexus to try again. Make sure only one copy of Symbiote is running.")
            }
        }
        do {
            try child.run()
            lifetime = pipe
            gateway = child
        } catch {
            show("Could not start Symbiote. Check that the entire app is installed in Applications.")
        }
    }

    private func stop() {
        guard let child = gateway else { return }
        gateway = nil
        defer { lifetime = nil }
        if child.isRunning {
            child.terminate()
            child.waitUntilExit()
        }
    }

    @objc func openNexus() {
        if gateway == nil { launch(false) }
        else { NSWorkspace.shared.open(URL(string: "https://symbiote.nexus/")!) }
    }

    @objc func toggleLogin() {
        let service = SMAppService.mainApp
        do {
            if service.status == .enabled { try service.unregister() }
            else { try service.register() }
            if service.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
        } catch {
            show("Could not change login settings. Make sure Symbiote is in Applications.")
        }
        loginItem.state = service.status == .enabled ? .on : .off
    }

    @objc func restart() {
        let alert = NSAlert()
        alert.messageText = "Restart Symbiote and reopen Nexus?"
        alert.informativeText = "This interrupts active sessions and renews an unfinished connection request."
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Restart")
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        stop()
        launch(false)
    }

    @objc func quit() { NSApp.terminate(nil) }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openNexus()
        return true
    }

    func applicationWillTerminate(_ notification: Notification) { stop() }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let desktop = Desktop()
    app.setActivationPolicy(.accessory)
    app.delegate = desktop
    withExtendedLifetime(desktop) { app.run() }
}
