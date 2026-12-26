// Pictures of the app's own views (the menu bar label and the dropdown) over
// demo data. Compiled together with AIUsageBar.swift by
// run.sh; the usage comes through the app's normal polling, from
// demo-engine.sh. Its windows stay outside the visible screen.
import AppKit
import SwiftUI

private final class OffscreenWindow: NSWindow {
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    // Drawn as the window in use, as the dropdown is when it opens: gauges
    // lose their colour in an inactive one.
    override var isKeyWindow: Bool { true }
    override var isMainWindow: Bool { true }
    // AppKit's own (private) questions behind that look, answered here so the
    // screenshot tool never has to take the focus from whoever is working.
    @objc(_hasActiveAppearance) var activeAppearance: Bool { true }
    @objc(_hasKeyAppearance) var keyAppearance: Bool { true }
    @objc(_hasActiveControls) var activeControls: Bool { true }
    @objc(hasKeyAppearance) var hasKeyAppearance: Bool { true }
}

private struct Dropdown: View {
    @ObservedObject var model: UsageModel

    var body: some View {
        VStack(spacing: 14) {
            MenuBarLabel(model: model)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color(nsColor: .windowBackgroundColor), in: RoundedRectangle(cornerRadius: 7))
            UsagePopover(model: model)
                .background(Color(nsColor: .windowBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
                .compositingGroup()
                .shadow(color: .black.opacity(0.35), radius: 18, y: 8)
        }
        .frame(width: 1040, height: 650)
        .background(Color(hexString: "#5b6b82"))
    }
}

@main
@MainActor
struct Shots {
    static func main() async throws {
        let folder = CommandLine.arguments[1]
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.finishLaunching()
        DEF.register(defaults: SETTINGS_DEFAULTS)

        let model = UsageModel.shared
        model.start()
        for _ in 0..<100 where model.snapshots.count < 2 { try await Task.sleep(for: .milliseconds(100)) }
        precondition(model.snapshots.count == 2, "no demo usage: \(model.errorText ?? "timed out")")

        try await capture(Dropdown(model: model), dark: false, to: "\(folder)/usage.png")
        try await capture(Dropdown(model: model), dark: true, to: "\(folder)/usage-dark.png")
    }

    static func capture(_ view: some View, dark: Bool, to path: String) async throws {
        let host = NSHostingView(rootView: view.environment(\.controlActiveState, .key))
        let window = OffscreenWindow(contentRect: NSRect(origin: NSPoint(x: -20_000, y: -20_000), size: host.fittingSize),
                                     styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.contentView = host
        window.orderFrontRegardless()
        try await Task.sleep(for: .milliseconds(800))

        let size = host.bounds.size   // always drawn at 2x
        guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2),
                                            pixelsHigh: Int(size.height * 2), bitsPerSample: 8, samplesPerPixel: 4,
                                            hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                                            bytesPerRow: 0, bitsPerPixel: 0) else { fatalError("no bitmap") }
        bitmap.size = size
        host.cacheDisplay(in: host.bounds, to: bitmap)
        try bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: path))
        window.orderOut(nil)
    }
}
