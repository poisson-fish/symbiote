// One human decision and one bounded operation per process. No unattended mode.
import AppKit
import Carbon.HIToolbox
import ScreenCaptureKit

func unlocked() -> Bool {
    guard let session = CGSessionCopyCurrentDictionary() as? [String:Any],
          session["kCGSSessionOnConsoleKey"] as? Bool == true,
          session["kCGSessionLoginDoneKey"] as? Bool == true,
          session["CGSSessionScreenIsLocked"] as? Bool != true
    else { return false }
    return !IsSecureEventInputEnabled()
}

func permitted() -> Bool {
    unlocked() && CGPreflightScreenCaptureAccess() && CGPreflightPostEventAccess()
}

let args = CommandLine.arguments
if args.count == 2 && args[1] == "--setup" {
    _ = CGRequestScreenCaptureAccess()
    _ = CGRequestPostEventAccess()
    exit(0)
}
guard permitted() else { exit(1) }
if args.count == 2 && args[1] == "--available" { exit(0) }
guard args.count == 4 || args.count == 6 else { exit(1) }
let point: CGPoint?
let operation: String
if args[3] == "click" && args.count == 6,
   let x = UInt16(args[4]), let y = UInt16(args[5]) {
    point = CGPoint(x: Int(x), y: Int(y))
    operation = "One left click at (\(x), \(y)) from the top left of the main display"
} else if args[3] == "capture" && args.count == 4 {
    point = nil
    operation = "One reduced JPEG of your main display, including visible private information"
} else {
    exit(1)
}

// Loss of the worker's dedicated pipe also stops the helper if its parent crashes.
let heartbeat = NSLock()
var lastBeat = ProcessInfo.processInfo.systemUptime
FileHandle.standardInput.readabilityHandler = { handle in
    if handle.availableData.isEmpty { exit(1) }
    heartbeat.withLock { lastBeat = ProcessInfo.processInfo.systemUptime }
}
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let panel = NSPanel(contentRect: NSRect(x:0,y:0,width:460,height:208),
                    styleMask:[.titled],backing:.buffered,defer:false)
panel.title = "Symbiote • Local desktop consent"
panel.level = .floating
panel.hidesOnDeactivate = false
panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
panel.center()
let title = NSTextField(wrappingLabelWithString: "\(args[1]) on \(args[2]) requests\n\(operation)")
title.frame = NSRect(x:20,y:112,width:420,height:76)
title.font = NSFont.boldSystemFont(ofSize:16)
let status = NSTextField(labelWithString:"Waiting for your decision")
status.frame = NSRect(x:20,y:76,width:420,height:26)
status.textColor = .systemRed
status.font = NSFont.boldSystemFont(ofSize:15)
let expires = ProcessInfo.processInfo.systemUptime + 20
let display = CGMainDisplayID()
let bounds = CGDisplayBounds(display)

@MainActor func check() {
    let fresh = heartbeat.withLock { ProcessInfo.processInfo.systemUptime - lastBeat < 1 }
    guard fresh, permitted(), ProcessInfo.processInfo.systemUptime < expires,
          panel.isVisible, panel.occlusionState.contains(.visible),
          CGMainDisplayID() == display, CGDisplayBounds(display) == bounds else { exit(1) }
}

@MainActor func executeOnce() {
    check()
    if let p = point {
        let local = CGPoint(x:p.x,y:bounds.height-p.y)
        guard bounds.contains(p), !panel.frame.contains(local),
              let down = CGEvent(mouseEventSource:nil,mouseType:.leftMouseDown,mouseCursorPosition:p,mouseButton:.left),
              let up = CGEvent(mouseEventSource:nil,mouseType:.leftMouseUp,mouseCursorPosition:p,mouseButton:.left)
        else { exit(1) }
        down.post(tap:.cghidEventTap)
        up.post(tap:.cghidEventTap)
        exit(0)
    }
    Task { @MainActor in
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(false,onScreenWindowsOnly:true)
            guard let main = content.displays.first(where: { $0.displayID == display }) else { exit(1) }
            let filter = SCContentFilter(display:main,excludingWindows:[])
            let config = SCStreamConfiguration()
            let scale = min(1.0, 640.0 / Double(max(main.width,main.height)))
            config.width = Int(Double(main.width)*scale)
            config.height = Int(Double(main.height)*scale)
            check()
            let image = try await SCScreenshotManager.captureImage(contentFilter:filter,configuration:config)
            let bitmap = NSBitmapImageRep(cgImage:image)
            for quality in [0.55,0.35,0.18,0.08] {
                if let data = bitmap.representation(using:.jpeg,properties:[.compressionFactor:quality]),
                   data.count <= 36000 {
                    check()
                    FileHandle.standardOutput.write(data.base64EncodedData())
                    exit(0)
                }
            }
        } catch {}
        exit(1)
    }
}

class Actions: NSObject {
    @objc func stop() { exit(1) }
    @MainActor @objc func allow(_ button:NSButton) {
        check()
        button.isEnabled = false
        status.stringValue = "Active • Stop within 3 seconds to cancel"
        DispatchQueue.main.asyncAfter(deadline:.now()+3) { executeOnce() }
    }
}
let actions = Actions()
let stop = NSButton(title:"Stop",target:actions,action:#selector(Actions.stop))
stop.keyEquivalent = "\u{1b}"
stop.frame = NSRect(x:18,y:18,width:200,height:46)
let allow = NSButton(title:"Allow once",target:actions,action:#selector(Actions.allow(_:)))
allow.frame = NSRect(x:240,y:18,width:200,height:46)
for view in [title,status,stop,allow] as [NSView] { panel.contentView?.addSubview(view) }
for event in [NSWorkspace.sessionDidResignActiveNotification,NSWorkspace.willSleepNotification,
              NSWorkspace.screensDidSleepNotification] {
    NSWorkspace.shared.notificationCenter.addObserver(forName:event,object:nil,queue:.main) { _ in exit(1) }
}
DistributedNotificationCenter.default().addObserver(forName:Notification.Name("com.apple.screenIsLocked"),
                                                    object:nil,queue:.main) { _ in exit(1) }
panel.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps:true)
Timer.scheduledTimer(withTimeInterval:0.2,repeats:true) { _ in MainActor.assumeIsolated { check() } }
app.run()
