import AppKit
import Foundation
import Security
import WebKit

private let kBundleId = "com.hcue.app"
private let kShowPopoverNotif = Notification.Name("com.hcue.app.showPopover")
private let kLaunchAgentLabel = "com.hcue.app"
private let kPanelWidth: CGFloat = 436
private let kPanelHeight: CGFloat = 444

final class CleanWebView: WKWebView {
    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        menu.removeAllItems()
    }
}

final class PopoverViewController: NSViewController {
    let webView: CleanWebView

    init(webView: CleanWebView) {
        self.webView = webView
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func loadView() {
        let container = NSView(frame: NSRect(x: 0, y: 0, width: kPanelWidth, height: kPanelHeight))
        container.wantsLayer = true
        container.layer?.backgroundColor = NSColor(srgbRed: 0x25 / 255.0, green: 0x28 / 255.0, blue: 0x30 / 255.0, alpha: 1.0).cgColor

        webView.frame = container.bounds
        webView.autoresizingMask = [.width, .height]
        container.addSubview(webView)
        self.view = container
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private var popover: NSPopover!
    private var webView: CleanWebView!
    private var pollTimer: Timer?
    private var backendProcess: Process?
    private var stdoutPipe: Pipe?
    private var readyBuffer = ""
    private var baseURL: String?
    private var authToken: String = ""
    private var isTerminating = false
    private var restartAttempts = 0
    private var currentDotHex = "#ADB6C5"
    private var statusTooltip = "H-Cue 自动预热"
    private var launchAgentURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents/\(kLaunchAgentLabel).plist")
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)

        authToken = generateToken()
        setupWebViewAndPopover()
        setupStatusItem()
        observeShowNotification()
        startBackend()

        pollTimer = Timer.scheduledTimer(withTimeInterval: 5.0, repeats: true) { [weak self] _ in
            self?.pollStatus()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        isTerminating = true
        pollTimer?.invalidate()
        pollTimer = nil
        stopBackend()
    }

    private func generateToken() -> String {
        var bytes = [UInt8](repeating: 0, count: 16)
        _ = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    private func setupWebViewAndPopover() {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        webView = CleanWebView(frame: NSRect(x: 0, y: 0, width: kPanelWidth, height: kPanelHeight), configuration: config)
        webView.setValue(false, forKey: "drawsBackground")

        let vc = PopoverViewController(webView: webView)
        popover = NSPopover()
        popover.contentSize = NSSize(width: kPanelWidth, height: kPanelHeight)
        popover.behavior = .transient
        popover.animates = true
        popover.appearance = NSAppearance(named: .darkAqua)
        popover.contentViewController = vc
    }

    private func setupStatusItem() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        guard let button = statusItem.button else { return }
        button.title = ""
        button.imagePosition = .imageOnly
        button.image = makeStatusIcon(hex: currentDotHex)
        button.toolTip = statusTooltip
        button.target = self
        button.action = #selector(handleStatusButtonClick(_:))
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])
    }

    private func observeShowNotification() {
        DistributedNotificationCenter.default().addObserver(
            forName: kShowPopoverNotif,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.showPopover()
        }
    }

    private func resolvedDotColor(hex: String, isDark: Bool) -> NSColor {
        switch hex.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() {
        case "#68DFA0": // 守护正常·绿
            return NSColor.fromHex(isDark ? "#4ADE80" : "#16A34A")!
        case "#65CCE6": // 刚回血·青蓝
            return NSColor.fromHex(isDark ? "#38BDF8" : "#0284C7")!
        case "#F2B866": // 低额度·琥珀
            return NSColor.fromHex(isDark ? "#FBBF24" : "#D97706")!
        case "#FF7C82": // 异常·珊瑚红
            return NSColor.fromHex(isDark ? "#F87171" : "#DC2626")!
        default:        // 关闭/其他·灰
            return NSColor.fromHex(isDark ? "#94A3B8" : "#64748B")!
        }
    }

    private func makeStatusIcon(hex: String) -> NSImage {
        let size = NSSize(width: 24, height: 18)
        let image = NSImage(size: size, flipped: false) { _ in
            let isDark = NSAppearance.currentDrawing().bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            let badgeColor = isDark
                ? NSColor.fromHex("#F5F6F9")!
                : NSColor.fromHex("#14171E")!

            // 1. 左侧主体圆角徽标（16 × 15 pt，圆角 3.8 pt）
            let badgeRect = NSRect(x: 1.0, y: 1.5, width: 16.0, height: 15.0)
            let badgePath = NSBezierPath(roundedRect: badgeRect, xRadius: 3.8, yRadius: 3.8)
            badgeColor.setFill()
            badgePath.fill()

            // 2. 镂空几何字母 H
            NSGraphicsContext.current?.saveGraphicsState()
            NSGraphicsContext.current?.cgContext.setBlendMode(.clear)
            let hPath = NSBezierPath()
            hPath.appendRect(NSRect(x: 4.2, y: 4.3, width: 2.3, height: 9.4))
            hPath.appendRect(NSRect(x: 11.5, y: 4.3, width: 2.3, height: 9.4))
            hPath.appendRect(NSRect(x: 6.2, y: 7.9, width: 5.6, height: 2.2))
            hPath.fill()

            // 3. 右下角隔离环（切开徽标右下角）
            let cx: CGFloat = 18.5
            let cy: CGFloat = 5.2
            let cutoutD: CGFloat = 11.2
            let cutoutRect = NSRect(x: cx - cutoutD / 2, y: cy - cutoutD / 2, width: cutoutD, height: cutoutD)
            NSBezierPath(ovalIn: cutoutRect).fill()
            NSGraphicsContext.current?.restoreGraphicsState()

            // 4. 高对比度实心状态圆点 + 细描边
            let dotD: CGFloat = 8.6
            let dotRect = NSRect(x: cx - dotD / 2, y: cy - dotD / 2, width: dotD, height: dotD)
            let dotPath = NSBezierPath(ovalIn: dotRect)
            self.resolvedDotColor(hex: hex, isDark: isDark).setFill()
            dotPath.fill()

            let ringColor = isDark
                ? NSColor(white: 0.0, alpha: 0.55)
                : NSColor(white: 0.0, alpha: 0.32)
            ringColor.setStroke()
            dotPath.lineWidth = 0.85
            dotPath.stroke()
            return true
        }
        image.isTemplate = false
        return image
    }

    private func updateStatusAppearance(dotHex: String, tooltip: String) {
        DispatchQueue.main.async { [weak self] in
            guard let self, let button = self.statusItem.button else { return }
            if self.currentDotHex != dotHex {
                self.currentDotHex = dotHex
                button.image = self.makeStatusIcon(hex: dotHex)
                button.needsDisplay = true
            }
            if self.statusTooltip != tooltip {
                self.statusTooltip = tooltip
                button.toolTip = tooltip
            }
        }
    }

    @objc private func handleStatusButtonClick(_ sender: NSStatusBarButton) {
        let event = NSApp.currentEvent
        let isRightClick = event?.type == .rightMouseUp
            || (event?.type == .leftMouseUp && event?.modifierFlags.contains(.control) == true)
        if isRightClick {
            showContextMenu(anchor: sender)
        } else {
            togglePopover()
        }
    }

    private func togglePopover() {
        if popover.isShown {
            popover.performClose(nil)
        } else {
            showPopover()
        }
    }

    private func showPopover() {
        guard let button = statusItem.button else { return }
        if !popover.isShown {
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        }
        NSApp.activate(ignoringOtherApps: true)
        webView.evaluateJavaScript("window.hcueRefreshView && window.hcueRefreshView()", completionHandler: nil)
    }

    private func showContextMenu(anchor: NSStatusBarButton) {
        if popover.isShown {
            popover.performClose(nil)
        }
        let menu = NSMenu()
        let refreshItem = NSMenuItem(title: "立即刷新额度", action: #selector(menuRefresh), keyEquivalent: "")
        refreshItem.target = self
        menu.addItem(refreshItem)

        menu.addItem(.separator())

        let autoStartItem = NSMenuItem(title: "开机自动启动", action: #selector(menuToggleAutoStart), keyEquivalent: "")
        autoStartItem.target = self
        autoStartItem.state = isLaunchAtLoginEnabled() ? .on : .off
        menu.addItem(autoStartItem)

        menu.addItem(.separator())

        let quitItem = NSMenuItem(title: "退出 H-Cue", action: #selector(menuQuit), keyEquivalent: "q")
        quitItem.target = self
        menu.addItem(quitItem)

        statusItem.menu = menu
        anchor.performClick(nil)
        statusItem.menu = nil
    }

    @objc private func menuRefresh() {
        guard let baseURL, let url = URL(string: "\(baseURL)/api/refresh") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue(authToken, forHTTPHeaderField: "X-HCue-Token")
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) {
                self?.pollStatus()
            }
        }.resume()
    }

    @objc private func menuToggleAutoStart() {
        if isLaunchAtLoginEnabled() {
            disableLaunchAtLogin()
        } else {
            enableLaunchAtLogin()
        }
    }

    @objc private func menuQuit() {
        NSApp.terminate(nil)
    }

    private func isLaunchAtLoginEnabled() -> Bool {
        FileManager.default.fileExists(atPath: launchAgentURL.path)
    }

    private func enableLaunchAtLogin() {
        let fm = FileManager.default
        let agentsDir = launchAgentURL.deletingLastPathComponent()
        try? fm.createDirectory(at: agentsDir, withIntermediateDirectories: true)

        let appExec = "/Applications/H-Cue.app/Contents/MacOS/H-Cue"
        let execPath = fm.isExecutableFile(atPath: appExec)
            ? appExec
            : (Bundle.main.executableURL?.path ?? appExec)

        let plist = """
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>\(kLaunchAgentLabel)</string>
    <key>ProgramArguments</key>
    <array>
        <string>\(execPath)</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"""
        do {
            try plist.write(to: launchAgentURL, atomically: true, encoding: .utf8)
        } catch {
            NSLog("H-Cue: failed to write LaunchAgent plist: \(error)")
        }
    }

    private func disableLaunchAtLogin() {
        try? FileManager.default.removeItem(at: launchAgentURL)
    }

    private func startBackend() {
        guard !isTerminating else { return }
        guard let execDir = Bundle.main.executableURL?.deletingLastPathComponent() else { return }
        let backendURL = execDir.appendingPathComponent("hcue-prewarm")
        guard FileManager.default.isExecutableFile(atPath: backendURL.path) else {
            updateStatusAppearance(dotHex: "#FF7C82", tooltip: "H-Cue：缺少内嵌核心 hcue-prewarm")
            return
        }

        let proc = Process()
        proc.executableURL = backendURL
        proc.arguments = ["ui", "--live", "--embed", "--port", "0", "--token", authToken]

        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = FileHandle.nullDevice
        stdoutPipe = pipe
        readyBuffer = ""

        pipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            guard !data.isEmpty, let text = String(data: data, encoding: .utf8) else { return }
            self?.consumeBackendOutput(text)
        }

        proc.terminationHandler = { [weak self] p in
            pipe.fileHandleForReading.readabilityHandler = nil
            guard let self else { return }
            DispatchQueue.main.async {
                self.backendProcess = nil
                if self.isTerminating {
                    return
                }
                self.baseURL = nil
                self.updateStatusAppearance(dotHex: "#FF7C82", tooltip: "H-Cue：后台服务已退出（代码 \(p.terminationStatus)）")
                if self.restartAttempts < 5 {
                    self.restartAttempts += 1
                    DispatchQueue.main.asyncAfter(deadline: .now() + 3.0) { [weak self] in
                        self?.startBackend()
                    }
                }
            }
        }

        do {
            try proc.run()
            backendProcess = proc
        } catch {
            updateStatusAppearance(dotHex: "#FF7C82", tooltip: "H-Cue：无法启动后台服务")
        }
    }

    private func consumeBackendOutput(_ chunk: String) {
        DispatchQueue.main.async { [weak self] in
            guard let self, self.baseURL == nil else { return }
            self.readyBuffer += chunk
            while let newline = self.readyBuffer.firstIndex(of: "\n") {
                let line = String(self.readyBuffer[..<newline]).trimmingCharacters(in: .whitespacesAndNewlines)
                self.readyBuffer = String(self.readyBuffer[self.readyBuffer.index(after: newline)...])
                if line.hasPrefix("HCUE_READY ") {
                    let urlStr = String(line.dropFirst("HCUE_READY ".count)).trimmingCharacters(in: .whitespaces)
                    self.baseURL = urlStr
                    self.restartAttempts = 0
                    if let target = URL(string: "\(urlStr)/?embed=1&token=\(self.authToken)") {
                        self.webView.load(URLRequest(url: target))
                    }
                    self.pollStatus()
                    break
                }
            }
        }
    }

    private func stopBackend() {
        stdoutPipe?.fileHandleForReading.readabilityHandler = nil
        guard let proc = backendProcess, proc.isRunning else {
            backendProcess = nil
            return
        }
        proc.terminate()
        let deadline = Date().addingTimeInterval(2.0)
        while proc.isRunning && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }
        if proc.isRunning {
            kill(proc.processIdentifier, SIGKILL)
        }
        backendProcess = nil
    }

    private func pollStatus() {
        guard let baseURL, let url = URL(string: "\(baseURL)/api/state") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue(authToken, forHTTPHeaderField: "X-HCue-Token")

        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            guard let self,
                  let http = resp as? HTTPURLResponse, http.statusCode == 200,
                  let data,
                  let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                return
            }
            let color = (json["capsule_color"] as? String) ?? "#ADB6C5"
            var tip = "H-Cue 自动预热"
            if let status = json["status"] as? [String: Any],
               let headline = status["headline"] as? String, !headline.isEmpty {
                tip = "H-Cue · \(headline)"
            }
            self.updateStatusAppearance(dotHex: color, tooltip: tip)
        }.resume()
    }
}

extension NSColor {
    static func fromHex(_ hex: String) -> NSColor? {
        let cleaned = hex.trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "#", with: "")
        guard cleaned.count == 6, let val = UInt32(cleaned, radix: 16) else { return nil }
        let r = CGFloat((val >> 16) & 0xFF) / 255.0
        let g = CGFloat((val >> 8) & 0xFF) / 255.0
        let b = CGFloat(val & 0xFF) / 255.0
        return NSColor(srgbRed: r, green: g, blue: b, alpha: 1.0)
    }
}

// Single-instance check before launching UI.
let existing = NSRunningApplication.runningApplications(withBundleIdentifier: kBundleId)
    .filter { $0.processIdentifier != ProcessInfo.processInfo.processIdentifier }
if !existing.isEmpty {
    DistributedNotificationCenter.default().postNotificationName(
        kShowPopoverNotif,
        object: nil,
        userInfo: nil,
        deliverImmediately: true
    )
    exit(0)
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
