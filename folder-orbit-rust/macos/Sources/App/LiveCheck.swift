#if ORCHID_UI_CHECKS
// In-process live check: `OrchidDisk --live-check <scan-root> <out-dir>`.
//
// It runs inside the real app, on the real on-screen window, so it needs no
// Accessibility permission. It drives the app through the same AppKit paths a
// user reaches (NSWindow.sendEvent with mouse and key events, a real NSMenu in
// tracking mode, the real Quick Look panel, NSWorkspace) but the events are
// synthesized by this process. That is NOT the same as a person clicking and
// typing: physical pointer and keyboard focus, and the system folder dialog's
// own UI, are still listed as manual steps in the report.

import AppKit
import CoreGraphics
import QuickLookUI

@MainActor
enum LiveCheck {
    private static var run: LiveRun?

    static func schedule(model: AppModel, root: URL, out: URL) {
        let r = LiveRun(model: model, root: root, out: out)
        run = r
        Task { @MainActor in await r.execute() }
    }
}

final class DispatchSemaphoreBox: @unchecked Sendable { var done = false }

/// What a popped-up menu looked like while AppKit was tracking it.
@MainActor
final class MenuProbe {
    var menu: NSMenu?
    var began = false
    var ended = false
    var openEarly = false
    var openLate = false
    var titles: [String] = []
    var enabled: [String: Bool] = [:]
    var payloadPaths: [ItemPath] = []
    var payloadResults: [UInt64] = []
}

@MainActor
final class LiveRun {
    struct Entry { let name: String; let ok: Bool; let detail: String }

    let model: AppModel
    let root: URL
    let out: URL
    var entries: [Entry] = []
    var shots: [String] = []
    var window: NSWindow?

    init(model: AppModel, root: URL, out: URL) {
        self.model = model
        self.root = root
        self.out = out
    }

    // MARK: plumbing

    func check(_ name: String, _ ok: Bool, _ detail: String = "") {
        entries.append(Entry(name: name, ok: ok, detail: detail))
        FileHandle.standardError.write(Data("[\(ok ? "PASS" : "FAIL")] \(name) \(detail)\n".utf8))
    }


    func pause(_ seconds: Double) async {
        try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
    }

    func wait(_ timeout: Double, _ condition: () -> Bool) async -> Bool {
        let end = Date().addingTimeInterval(timeout)
        while Date() < end {
            if condition() { return true }
            await pause(0.05)
        }
        return condition()
    }

    func shell(_ tool: String, _ args: [String]) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        try? p.run()
        p.waitUntilExit()
    }

    func shot(_ name: String, fullScreen: Bool = false) {
        let file = out.appendingPathComponent("\(name).png").path
        if fullScreen || window == nil {
            shell("/usr/sbin/screencapture", ["-x", file])
        } else {
            shell("/usr/sbin/screencapture", ["-x", "-o", "-l\(window!.windowNumber)", file])
        }
        shots.append("\(name).png")
    }

    func find<T: NSView>(_ type: T.Type, in view: NSView) -> T? {
        if let hit = view as? T { return hit }
        for sub in view.subviews { if let hit = find(type, in: sub) { return hit } }
        return nil
    }

    var table: RankedTable? { window?.contentView.flatMap { find(RankedTable.self, in: $0) } }
    var sunburst: SunburstView? { window?.contentView.flatMap { find(SunburstView.self, in: $0) } }

    func ownerWindowTitles(_ owner: String) -> [String] {
        guard let list = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]] else { return [] }
        return list.compactMap { info in
            guard (info[kCGWindowOwnerName as String] as? String) == owner,
                  let name = info[kCGWindowName as String] as? String, !name.isEmpty else { return nil }
            return name
        }
    }

    // MARK: engine helpers

    func rowIndex(named name: String) -> Int? {
        for i in 0..<model.chart.rankedCount where model.engine.row(i)?.name == name { return i }
        return nil
    }

    func path(of name: String) -> ItemPath? {
        rowIndex(named: name).flatMap(model.engine.rowPath)
    }

    func rowNames() -> [String] {
        (0..<model.chart.rankedCount).compactMap { model.engine.row($0)?.name }
    }

    func url(_ path: ItemPath) -> URL? {
        guard let id = model.ref(path)?.resultID, case .success(let u) = model.engine.itemURL(path, resultID: id) else { return nil }
        return u
    }

    func settle() async { await pause(0.45) }

    // MARK: synthesized events

    func mouseEvent(_ type: NSEvent.EventType, in view: NSView, at point: CGPoint, flags: NSEvent.ModifierFlags = []) -> NSEvent? {
        guard let window = view.window else { return nil }
        return NSEvent.mouseEvent(with: type, location: view.convert(point, to: nil), modifierFlags: flags,
                                  timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                  context: nil, eventNumber: 0, clickCount: 1, pressure: 1)
    }

    func keyEvent(_ code: UInt16, _ chars: String) -> NSEvent? {
        guard let window else { return nil }
        return NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                context: nil, characters: chars, charactersIgnoringModifiers: chars,
                                isARepeat: false, keyCode: code)
    }

    func press(_ code: UInt16, _ chars: String) async {
        if let event = keyEvent(code, chars) { window?.sendEvent(event) }
        await pause(0.6)
    }

    /// Sends `event` through the window, which opens a real NSMenu in tracking
    /// mode. Timers in the common modes keep firing while the menu is open, so
    /// they inspect it at 0.5 s and 1.5 s with no input, run `during`, then close it.
    func popUp(_ event: NSEvent, during: @escaping (MenuProbe) -> Void) async -> MenuProbe {
        let probe = MenuProbe()
        let center = NotificationCenter.default
        let began = center.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { note in
            MainActor.assumeIsolated {
                probe.began = true
                if probe.menu == nil { probe.menu = note.object as? NSMenu }
            }
        }
        let ended = center.addObserver(forName: NSMenu.didEndTrackingNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { probe.ended = true }
        }
        func timer(_ delay: Double, _ body: @escaping @MainActor () -> Void) {
            let t = Timer(timeInterval: delay, repeats: false) { _ in Task { @MainActor in body() } }
            RunLoop.main.add(t, forMode: .common)
        }
        timer(0.5) { probe.openEarly = probe.began && !probe.ended }
        timer(1.5) {
            probe.openLate = probe.began && !probe.ended
            if let menu = probe.menu {
                probe.titles = menu.items.map(\.title)
                for item in menu.items { probe.enabled[item.title] = item.isEnabled }
                for item in menu.items {
                    if let payload = item.representedObject as? MenuPayload {
                        probe.payloadPaths.append(payload.ref.path)
                        probe.payloadResults.append(payload.ref.resultID)
                    }
                }
            }
            during(probe)
        }
        timer(2.0) { probe.menu?.cancelTracking() }
        timer(8.0) { probe.menu?.cancelTracking() }
        // Start tracking from a run-loop timer, not from a main-queue block: the
        // tracking loop is nested, and it can only service main-queue work (the
        // probe timers' Tasks, notifications) if no main-queue block is running.
        let target = window
        nonisolated(unsafe) let sent = event
        let gate = DispatchSemaphoreBox()
        let starter = Timer(timeInterval: 0.01, repeats: false) { _ in
            target?.sendEvent(sent)
            gate.done = true
        }
        RunLoop.main.add(starter, forMode: .common)
        _ = await wait(15) { gate.done }
        center.removeObserver(began)
        center.removeObserver(ended)
        await pause(0.2)
        return probe
    }

    func rowPoint(_ name: String) -> CGPoint? {
        guard let table, let row = rowIndex(named: name) else { return nil }
        table.scrollRowToVisible(row)
        let rect = table.rect(ofRow: row)
        return CGPoint(x: rect.midX, y: rect.midY)
    }

    /// A point inside the sunburst segment for `path`, found with the real hit test.
    func sunburstPoint(for target: ItemPath) -> CGPoint? {
        guard let view = sunburst else { return nil }
        var y: CGFloat = 4
        while y < view.bounds.height {
            var x: CGFloat = 4
            while x < view.bounds.width {
                if view.itemPath(at: CGPoint(x: x, y: y)) == target { return CGPoint(x: x, y: y) }
                x += 5
            }
            y += 5
        }
        return nil
    }

    func menuIndex(_ probe: MenuProbe, _ action: ItemAction) -> Int? {
        probe.menu?.items.firstIndex { ($0.representedObject as? MenuPayload)?.action == action }
    }

    func focusTable() async {
        window?.makeKeyAndOrderFront(nil)
        if let table { window?.makeFirstResponder(table) }
        await pause(0.2)
    }

    // MARK: the run

    func execute() async {
        try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
        let t0 = Date()
        let up = await wait(10) { NSApp.windows.contains { $0.isVisible && $0.contentView != nil && $0.title == "OrchidDisk" } }
        window = NSApp.windows.first { $0.isVisible && $0.title == "OrchidDisk" }
        if window == nil {
            let all = NSApp.windows.map { "\($0.title)|\($0.isVisible)|\(type(of: $0))" }
            let onScreen = (CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]] ?? [])
                .filter { ($0[kCGWindowOwnerPID as String] as? Int32) == ProcessInfo.processInfo.processIdentifier }.count
            FileHandle.standardError.write(Data("windows: \(all) cgwindows=\(onScreen) waited=\(Date().timeIntervalSince(t0)) policy=\(NSApp.activationPolicy().rawValue) active=\(NSApp.isActive)\n".utf8))
        }
        check("window is on screen", up && window != nil, "title=\(window?.title ?? "none") frame=\(window?.frame ?? .zero)")
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        window?.setContentSize(NSSize(width: 1100, height: 720))
        await pause(1.2)

        await launchAndPicker()
        await finishScan()
        await menusAndKeys()
        await osActions()
        await staleMenu()
        await darkMode()
        finish()
    }

    func launchAndPicker() async {
        check("nothing scans on launch", model.state.status == .idle && model.state.scanID == 0,
              "status=\(model.state.status) scanID=\(model.state.scanID)")
        check("disk picker lists disks", !model.volumes.isEmpty, "\(model.volumes.count) volume(s): \(model.volumes.map(\.name))")
        shot("01-idle-disk-picker")

        // Selecting a disk must not start a scan; Scan with no disk is refused.
        model.scanSelected()
        check("Scan with no disk selected is refused", model.state.status == .idle && model.notice != nil, "notice=\(model.notice ?? "none")")
        if let first = model.volumes.first(where: { $0.canScan }) {
            model.selectVolume(first.index)
            await pause(0.3)
            check("selecting a disk does not start a scan", model.state.status == .idle && model.state.scanID == 0,
                  "selected=\(first.name)")
            model.selectVolume(nil)
        }

        // Folder picker: opening it scans nothing; cancelling it scans nothing.
        let before = model.state.scanID
        model.chooseFolder()
        let opened = await wait(5) { self.model.openPanel != nil }
        await pause(1.0)
        check("Choose Folder opens a system panel", opened, "panel title=\(model.openPanel?.title ?? "none")")
        check("an open panel does not start a scan", model.state.scanID == before && model.state.status == .idle)
        shot("02-open-panel", fullScreen: true)
        model.openPanel?.cancel(nil)
        await pause(0.8)
        check("cancelling the panel scans nothing", model.state.scanID == before && model.state.status == .idle,
              "status=\(model.state.status) scanID=\(model.state.scanID)")

        // Confirming the system dialog is a manual step: driving its remote view
        // in-process hangs. The panel's completion handler calls scanFolder, so
        // that same entry point is used here with the synthetic folder.
        model.scanFolder(root)
        let started = await wait(4) { self.model.state.scanID != before }
        check("scanFolder (the picker's confirm entry point) starts exactly that scan", started,
              "scanID=\(model.state.scanID) target=\(model.targetLabel)")
    }

    func finishScan() async {
        let done = await wait(30) { self.model.state.status == .finished }
        let s = model.state.summary
        check("SwiftUI scan of the synthetic folder finishes", done,
              "bytes=\(s.logicalBytes) files=\(s.regularFiles) dirs=\(s.directories) skips=\(s.policySkips) unreadable=\(s.unreadable) complete=\(s.complete)")
        check("accounting matches the fixture (100000 bytes, 5 files)", s.logicalBytes == 100_000 && s.regularFiles == 5)
        check("Disk Usage is the default and the shown total is the allocated total",
              model.state.metric == .diskUsage && s.presentedBytes == s.allocatedBytes,
              "metric=\(model.state.metric.name) presented=\(s.presentedBytes) allocated=\(s.allocatedBytes)")
        await settle()
        window?.makeKeyAndOrderFront(nil)
        shot("03-scan-finished")
        let names = rowNames()
        check("ranked list shows every top-level item, empty ones too", Set(names) == ["Big Folder's Data", "it's a report.txt", "plain.dat", "empty folder", "zero.txt"],
              "rows=\(names)")
        check("sunburst and list are on screen", sunburst != nil && table != nil)
    }

    func menusAndKeys() async {
        await focusTable()
        guard let aName = Optional("it's a report.txt"), let bName = Optional("plain.dat"),
              let a = path(of: aName), let b = path(of: bName),
              let bRef = model.ref(b) else { check("rows found for the menu checks", false); return }

        // 1. Right-click on the list row A while B is the selected item.
        model.select(bRef)
        await settle()
        check("precondition: B is the selected item", model.engine.selectedPath() == b)
        if let table, let point = rowPoint(aName), let ev = mouseEvent(.rightMouseDown, in: table, at: point) {
            let probe = await popUp(ev) { p in self.shot("04-list-context-menu", fullScreen: true) }
            reportMenu("list right-click", probe, expect: a, expectedActions: [.expand, .preview, .showInFinder, .openInTerminal, .moveToCollector], isFile: true)
            check("list right-click: selection follows the pointed item", model.engine.selectedPath() == a)
        } else { check("list right-click event could be built", false) }

        // 2. Control-click on the list row.
        model.select(bRef)
        await settle()
        if let table, let point = rowPoint(aName), let ev = mouseEvent(.leftMouseDown, in: table, at: point, flags: [.control]) {
            let probe = await popUp(ev) { _ in }
            reportMenu("list Control-click", probe, expect: a, expectedActions: nil, isFile: true)
        } else { check("list Control-click event could be built", false) }

        // 3. Right-click and Control-click on the sunburst segment of a folder.
        let folderName = "Big Folder's Data"
        if let folder = path(of: folderName), let view = sunburst, let point = sunburstPoint(for: folder) {
            model.select(bRef)
            await settle()
            if let ev = mouseEvent(.rightMouseDown, in: view, at: point) {
                let probe = await popUp(ev) { _ in self.shot("05-sunburst-context-menu", fullScreen: true) }
                reportMenu("sunburst right-click", probe, expect: folder, expectedActions: nil, isFile: false)
            }
            model.select(bRef)
            await settle()
            if let ev = mouseEvent(.leftMouseDown, in: view, at: point, flags: [.control]) {
                let probe = await popUp(ev) { _ in }
                reportMenu("sunburst Control-click", probe, expect: folder, expectedActions: nil, isFile: false)
            }
        } else { check("a sunburst point for the folder segment was found", false) }

        // 4. Choosing Preview from a menu acts on the pointed item (A), not B.
        model.select(bRef)
        await settle()
        if let table, let point = rowPoint(aName), let ev = mouseEvent(.rightMouseDown, in: table, at: point) {
            let marker = model.dispatched.count
            let probe = await popUp(ev) { p in
                if let i = self.menuIndex(p, .preview) { p.menu?.performActionForItem(at: i) }
            }
            _ = probe
            await pause(1.0)
            let sent = model.dispatched.dropFirst(marker).last
            check("menu Preview acts on the pointed item, not the selected one",
                  sent?.action == .preview && sent?.url == url(a), "acted on \(sent?.url.lastPathComponent ?? "nothing")")
            check("Quick Look panel shows the pointed item", QuickLookController.shared.isVisible && QuickLookController.shared.currentURL == url(a))
            shot("06-preview-from-menu", fullScreen: true)
            QuickLookController.shared.close()
        }

        // 5. Space previews the focused row and the panel follows Up/Down.
        await focusTable()
        if let first = path(of: rowNames()[0]), let ref = model.ref(first) {
            model.select(ref)
            await settle()
            check("keyboard focus is on the ranked list", window?.firstResponder === table)
            await press(49, " ")
            let focused = model.focusedItem()
            check("Space opens Quick Look on the focused row",
                  QuickLookController.shared.isVisible && QuickLookController.shared.currentURL == focused.flatMap { url($0.path) },
                  "focused=\(focused.flatMap { url($0.path) }?.lastPathComponent ?? "none") panel=\(QuickLookController.shared.currentURL?.lastPathComponent ?? "none")")
            shot("07-space-preview", fullScreen: true)
            await press(125, "\u{F701}")
            let moved = model.focusedItem()
            check("Down moves the preview to the next row",
                  QuickLookController.shared.currentURL == moved.flatMap { url($0.path) } && moved?.path != focused?.path,
                  "panel=\(QuickLookController.shared.currentURL?.lastPathComponent ?? "none")")
            await press(49, " ")
            check("Space again closes the panel", !QuickLookController.shared.isVisible)
        }
    }

    func reportMenu(_ label: String, _ probe: MenuProbe, expect: ItemPath, expectedActions: [ItemAction]?, isFile: Bool) {
        check("\(label): a native menu opened", probe.began, "titles=\(probe.titles)")
        check("\(label): menu stays open with no input (0.5 s and 1.5 s)", probe.openEarly && probe.openLate)
        check("\(label): every entry acts on the pointed item, not the selected one",
              !probe.payloadPaths.isEmpty && probe.payloadPaths.allSatisfy { $0 == expect }, "paths=\(probe.payloadPaths)")
        check("\(label): menu belongs to the current result",
              !probe.payloadResults.isEmpty && probe.payloadResults.allSatisfy { $0 == model.resultID })
        check("\(label): Move to Collector is disabled", probe.enabled.contains { $0.key.contains("Collector") && !$0.value },
              "enabled=\(probe.enabled)")
        if let expectedActions, let menu = probe.menu {
            let got = menu.items.compactMap { ($0.representedObject as? MenuPayload)?.action }
            check("\(label): actions come from the engine", got == expectedActions || Set(got) == Set(expectedActions.filter { isFile ? $0 != .expand : true }), "got=\(got)")
        }
    }

    func osActions() async {
        // Drill into the folder so the Finder window title identifies the target.
        guard let folder = path(of: "Big Folder's Data") else { check("folder row found", false); return }
        model.drill(to: folder)
        await settle()
        let rows = rowNames()
        check("drilling shows the folder's own items", Set(rows) == ["inner file.txt", "sub dir"], "rows=\(rows)")
        guard let file = path(of: "inner file.txt"), let dir = path(of: "sub dir"),
              let dirRef = model.ref(dir), let table else { return }
        let finderBefore = ownerWindowTitles("Finder")
        let terminalBefore = ownerWindowTitles("Terminal")

        // A = the file, B = sub dir selected: Show in Finder must act on A.
        model.select(dirRef)
        await settle()
        func act(_ name: String, _ action: ItemAction) async -> (action: ItemAction, url: URL)? {
            guard let p = rowPoint(name), let ev = mouseEvent(.rightMouseDown, in: table, at: p) else { return nil }
            let marker = model.dispatched.count
            _ = await popUp(ev) { probe in
                if let i = self.menuIndex(probe, action) { probe.menu?.performActionForItem(at: i) }
            }
            return model.dispatched.dropFirst(marker).last
        }

        let reveal = await act("inner file.txt", .showInFinder)
        check("Show in Finder (file) sends the pointed file", reveal?.url == url(file), "\(reveal?.url.path ?? "nothing")")
        let appeared = await wait(6) {
            self.ownerWindowTitles("Finder").contains("Big Folder's Data") && !finderBefore.contains("Big Folder's Data")
        }
        check("a Finder window for the file's folder appeared", appeared || finderBefore.contains("Big Folder's Data"),
              "finder windows now=\(ownerWindowTitles("Finder"))")
        shot("08-finder-reveal", fullScreen: true)

        window?.makeKeyAndOrderFront(nil)
        await pause(0.5)
        if let fileRef = model.ref(file) { model.select(fileRef) }
        await settle()
        let revealDir = await act("sub dir", .showInFinder)
        check("Show in Finder (folder) sends the pointed folder, not the selected file", revealDir?.url == url(dir), "\(revealDir?.url.path ?? "nothing")")

        window?.makeKeyAndOrderFront(nil)
        await pause(0.5)
        let termDir = await act("sub dir", .openInTerminal)
        check("Open in Terminal (folder) sends that folder", termDir?.url == url(dir), "\(termDir?.url.path ?? "nothing")")
        let termWin = await wait(8) { self.ownerWindowTitles("Terminal").contains { $0.contains("sub dir") } }
        check("a Terminal window for 'sub dir' appeared", termWin, "terminal windows=\(ownerWindowTitles("Terminal"))")

        window?.makeKeyAndOrderFront(nil)
        await pause(0.5)
        let termFile = await act("inner file.txt", .openInTerminal)
        check("Open in Terminal (file) sends the file's folder", termFile?.url.standardizedFileURL.path == url(file)?.deletingLastPathComponent().standardizedFileURL.path, "\(termFile?.url.path ?? "nothing")")
        shot("09-terminal-open", fullScreen: true)
        _ = terminalBefore
        window?.makeKeyAndOrderFront(nil)
        await pause(0.5)
        model.drill(to: [])
        await settle()
    }

    func staleMenu() async {
        guard let a = path(of: "it's a report.txt"), let ref = model.ref(a),
              case .success(let actions) = model.engine.actions(for: a, resultID: ref.resultID),
              actions.contains(.preview), let menu = ContextMenuBuilder.menu(for: a, model: model),
              let index = menu.items.firstIndex(where: { ($0.representedObject as? MenuPayload)?.action == .preview })
        else { check("stale-menu setup", false); return }
        let oldID = model.resultID
        model.scanFolder(root)
        let done = await wait(30) { self.model.state.status == .finished && self.model.resultID != oldID }
        check("a new scan gives a new result ID", done, "old=\(oldID) new=\(model.resultID)")
        let marker = model.dispatched.count
        menu.performActionForItem(at: index)
        check("a menu built for the old result is rejected after a rescan",
              model.dispatched.count == marker && model.notice == EngineError.staleResult.message, "notice=\(model.notice ?? "none")")
        QuickLookController.shared.close()
    }

    func darkMode() async {
        let original = NSApp.appearance
        NSApp.appearance = NSAppearance(named: .darkAqua)
        await pause(0.8)
        window?.makeKeyAndOrderFront(nil)
        shot("10-dark-mode")
        NSApp.appearance = NSAppearance(named: .aqua)
        await pause(0.8)
        shot("11-light-mode")
        NSApp.appearance = original
    }

    func finish() {
        let failed = entries.filter { !$0.ok }
        var text = "# OrchidDisk live check\n\n"
        text += "Scan root: `\(root.path)` (synthetic)  \nOS: \(ProcessInfo.processInfo.operatingSystemVersionString)  \n"
        text += "Engine: \(Engine.version)\n\n"
        text += "Method: in-process on the real window. Events are synthesized by the app (NSWindow.sendEvent, real NSMenu tracking, real Quick Look panel, NSWorkspace). A physical mouse, keyboard focus and the system dialog's own UI were not exercised.\n\n"
        text += "Result: \(entries.count - failed.count) passed, \(failed.count) failed\n\n"
        for e in entries {
            text += "- [\(e.ok ? "PASS" : "FAIL")] \(e.name)" + (e.detail.isEmpty ? "" : " — \(e.detail)") + "\n"
        }
        text += "\nScreenshots: \(shots.joined(separator: ", "))\n"
        try? text.write(to: out.appendingPathComponent("report.md"), atomically: true, encoding: .utf8)
        print(text)
        model.cancel()
        exit(failed.isEmpty ? 0 : 1)
    }
}
#endif
