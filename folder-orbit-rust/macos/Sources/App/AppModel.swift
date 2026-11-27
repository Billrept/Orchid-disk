// Swift-side state holder. It owns no scanning, accounting, navigation or
// action rules: it forwards user actions to the Rust engine, mirrors the
// engine's state for the views, and re-checks the result ID and the item on
// disk immediately before any OS action.

import AppKit
import Combine
import Foundation
import QuickLookUI

/// The result and item a menu or key press was built for. Carried with the
/// menu so a menu that outlives its result cannot act on a different one.
struct ItemRef: Equatable {
    let path: ItemPath
    let resultID: UInt64
}

@MainActor
final class AppModel: ObservableObject {
    let engine: Engine

    @Published private(set) var state = EngineState()
    @Published private(set) var volumes: [VolumeEntry] = []
    @Published private(set) var chart = ChartInfo()
    @Published private(set) var crumbs: [Crumb] = []
    @Published private(set) var viewport = Viewport()
    @Published private(set) var issues = IssueSummary()
    @Published var showIssues = false
    @Published private(set) var reportLabel = ""
    @Published private(set) var targetLabel = ""
    @Published private(set) var failure: String?
    @Published private(set) var scanBlock: EngineError?
    @Published private(set) var canChooseFolder = true
    @Published var notice: String?
    /// Bumped whenever anything the explorer draws may have changed.
    @Published private(set) var revision = 0

    /// The open panel while it is showing (kept so the live check can drive it).
    private(set) var openPanel: NSOpenPanel?
    private var timer: Timer?
    private var ticks = 0
    private var issuesFor: UInt64 = 0
    private let scanTiming = ProcessInfo.processInfo.environment["ORCHID_SCAN_TIMING"] != nil
    private var scanStartedAt: UInt64?
    private var resultObservedAt: UInt64?
    #if ORCHID_UI_CHECKS
    /// Recorded for the in-process live check: each OS action actually sent.
    private(set) var dispatched: [(action: ItemAction, url: URL)] = []
    #endif

    init?() {
        guard let engine = Engine() else { return nil }
        self.engine = engine
        volumes = engine.volumes()
        QuickLookController.shared.model = self
        sync()
    }

    /// Starts polling the engine. Polling and volume refresh never start a scan.
    func start() {
        guard timer == nil else { return }
        timer = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tick() }
        }
        RunLoop.main.add(timer!, forMode: .common)
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }

    func tick() {
        ticks += 1
        if ticks % 20 == 0 {
            engine.refresh()
            let latest = engine.volumes()
            if latest != volumes { volumes = latest }
        }
        sync()
    }

    /// Pulls the engine's state. Cheap when nothing changed.
    func sync() {
        let latest = engine.poll()
        if scanTiming, latest.resultID != state.resultID, latest.status == .finished,
           scanStartedAt != nil {
            resultObservedAt = DispatchTime.now().uptimeNanoseconds
        }
        let changed = latest != state
        // Scan progress ticks must not rebuild the chart of the retained report.
        var quiet = latest
        quiet.hasProgress = state.hasProgress; quiet.entriesVisited = state.entriesVisited
        quiet.bytesCounted = state.bytesCounted
        let redraw = quiet != state || latest.status != state.status
        if changed { state = latest }
        let block = engine.canScan
        if block != scanBlock { scanBlock = block }
        let choose = engine.canChooseFolder
        if choose != canChooseFolder { canChooseFolder = choose }
        if changed {
            targetLabel = engine.targetLabel
            failure = latest.status == .failed ? engine.failureMessage : nil
            reportLabel = latest.hasReport ? (engine.reportLabel ?? "") : ""
            if redraw { reloadChart() }
        }
    }

    func reloadChart() {
        chart = engine.chart()
        crumbs = chart.available ? engine.crumbs() : []
        let latest = engine.viewport
        if latest != viewport { viewport = latest }
        // Scan Issues belong to the report; reload them only when it changes.
        if state.resultID != issuesFor || !chart.available {
            issuesFor = state.resultID
            issues = chart.available ? engine.issues() : IssueSummary()
            if !chart.available { showIssues = false }
        }
        revision += 1
    }

    func reportDrawn() {
        guard let started = scanStartedAt, let observed = resultObservedAt else { return }
        let now = DispatchTime.now().uptimeNanoseconds
        scanStartedAt = nil
        resultObservedAt = nil
        let line = "orchiddisk scan_to_report_ms=\((now - started) / 1_000_000) result_to_first_chart_ms=\((now - observed) / 1_000_000)\n"
        FileHandle.standardError.write(Data(line.utf8))
    }

    // MARK: size metric (never scans)

    /// Switches between Disk Usage and Logical Size. The engine shows the
    /// retained report again in the new metric with its drill and selection
    /// reset, and gives it a new result ID, so any open menu or preview
    /// built for the old order is stale.
    func setMetric(_ metric: SizeMetric) {
        guard metric != state.metric else { return }
        QuickLookController.shared.close()
        engine.setMetric(metric)
        sync()
        reloadChart()
    }

    // MARK: screens (cached state only; none of these scan)

    func goBack() { engine.goBack(); afterNavigation() }
    func goForward() { engine.goForward(); afterNavigation() }
    func showPicker() { engine.showPicker(); afterNavigation() }

    func showReport() {
        _ = engine.showReport()
        afterNavigation()
    }

    private func afterNavigation() {
        sync()
        reloadChart()
        refreshPreview()
    }

    /// A breadcrumb inside the scanned tree. Context crumbs are refused.
    func goToCrumb(_ crumb: Crumb) {
        if let error = engine.goToCrumb(crumb.index) { notice = error.message }
        afterNavigation()
    }

    // MARK: zoom and pan (the engine owns the transform; the view draws with it)

    func zoom(aboutX x: Double, y: Double, factor: Double) {
        engine.zoom(aboutX: x, y: y, factor: factor)
        viewportChanged()
    }

    func pan(dx: Double, dy: Double) {
        engine.pan(dx: dx, dy: dy)
        viewportChanged()
    }

    func resetZoom() {
        engine.resetZoom()
        viewportChanged()
    }

    private func viewportChanged() {
        let latest = engine.viewport
        if latest != viewport { viewport = latest }
    }

    func openIssues() {
        issues = engine.issues()
        showIssues = true
    }

    // MARK: user actions that may start or stop a scan

    func selectVolume(_ index: Int?) {
        engine.selectVolume(index)
        volumes = engine.volumes()
        notice = nil
        sync()
    }

    /// Scans the selected disk. Used by the in-process live check; the UI
    /// uses `scan(_:)` from a disk row.
    func scanSelected() {
        notice = engine.scanSelected()?.message
        volumes = engine.volumes()
        sync()
    }

    /// A disk row's Scan button: selects that disk, then scans it.
    func scan(_ volume: VolumeEntry) {
        let started = scanTiming ? DispatchTime.now().uptimeNanoseconds : nil
        engine.selectVolume(volume.index)
        notice = engine.scanSelected()?.message
        if notice == nil { scanStartedAt = started; resultObservedAt = nil }
        volumes = engine.volumes()
        sync()
    }

    /// Choose Folder…: a scan starts only after the user confirms a folder.
    func chooseFolder() {
        guard canChooseFolder else { return }
        let panel = NSOpenPanel()
        panel.title = "Choose a folder to scan"
        panel.prompt = "Scan"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = false
        panel.allowsMultipleSelection = false
        openPanel = panel
        panel.begin { [weak self] response in
            Task { @MainActor in
                if self?.openPanel === panel { self?.openPanel = nil }
                // A cancelled panel schedules nothing.
                guard response == .OK, let url = panel.url else { return }
                self?.scanFolder(url)
            }
        }
    }

    func scanFolder(_ url: URL) {
        let started = scanTiming ? DispatchTime.now().uptimeNanoseconds : nil
        notice = engine.scanFolder(url)?.message
        if notice == nil { scanStartedAt = started; resultObservedAt = nil }
        volumes = engine.volumes()
        sync()
    }

    func cancel() {
        scanStartedAt = nil
        resultObservedAt = nil
        engine.cancel()
        notice = nil
        sync()
    }

    // MARK: explorer actions (all forwarded to Rust)

    /// ID of the retained report (0 when there is none). It stays the same
    /// while a newer scan runs or after a cancel, until a new report replaces it.
    var resultID: UInt64 { state.hasReport ? state.resultID : 0 }

    func ref(_ path: ItemPath) -> ItemRef? {
        resultID == 0 ? nil : ItemRef(path: path, resultID: resultID)
    }

    func select(_ ref: ItemRef) {
        if let error = engine.select(ref.path, resultID: ref.resultID) { notice = error.message }
        reloadChart()
    }

    func drill(to path: ItemPath) {
        guard let ref = ref(path) else { return }
        if let error = engine.drill(to: ref.path, resultID: ref.resultID) { notice = error.message }
        reloadChart()
        refreshPreview()
    }

    func navigate(_ action: Navigation) {
        let moved = engine.navigate(action)
        // Moving the cursor with Up/Down also selects that row, so the list
        // and the chart always agree on one item.
        if moved, action == .up || action == .down, let item = focusedItem() {
            _ = engine.select(item.path, resultID: item.resultID)
        }
        if moved { reloadChart() }
        refreshPreview()
    }

    /// The row the keyboard cursor is on, as an item reference.
    func focusedItem() -> ItemRef? {
        guard chart.available, let cursor = chart.cursor else { return nil }
        guard let path = engine.rowPath(cursor) else { return nil }
        return ref(path)
    }

    // MARK: OS actions

    /// Runs one context action on `ref`, after re-checking that the result is
    /// still current and the item still exists. Returns the URL acted on.
    @discardableResult
    func perform(_ action: ItemAction, on ref: ItemRef) -> URL? {
        guard Engine.isEnabled(action) else { return nil }
        guard ref.resultID == resultID else {
            notice = EngineError.staleResult.message
            return nil
        }
        if let error = engine.verify(ref.path, resultID: ref.resultID) {
            notice = error.message
            return nil
        }
        notice = nil
        switch action {
        case .expand:
            drill(to: ref.path)
            return nil
        case .preview:
            guard case .success(let url) = engine.itemURL(ref.path, resultID: ref.resultID) else { return nil }
            QuickLookController.shared.show(url)
            #if ORCHID_UI_CHECKS
            dispatched.append((action, url))
            #endif
            return url
        case .showInFinder:
            guard case .success(let url) = engine.itemURL(ref.path, resultID: ref.resultID) else { return nil }
            NSWorkspace.shared.activateFileViewerSelecting([url])
            #if ORCHID_UI_CHECKS
            dispatched.append((action, url))
            #endif
            return url
        case .openInTerminal:
            guard case .success(let url) = engine.terminalURL(ref.path, resultID: ref.resultID) else { return nil }
            guard let terminal = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.Terminal") else {
                notice = "Terminal could not be found."
                return nil
            }
            NSWorkspace.shared.open([url], withApplicationAt: terminal, configuration: NSWorkspace.OpenConfiguration())
            #if ORCHID_UI_CHECKS
            dispatched.append((action, url))
            #endif
            return url
        case .moveToCollector:
            return nil
        }
    }

    /// Updates an open Quick Look panel to follow the keyboard cursor.
    func refreshPreview() {
        guard QuickLookController.shared.isVisible else { return }
        guard let ref = focusedItem(), engine.verify(ref.path, resultID: ref.resultID) == nil,
              case .success(let url) = engine.itemURL(ref.path, resultID: ref.resultID)
        else { return }
        QuickLookController.shared.show(url)
    }

    /// Space: preview the focused row, or close the panel if it is already
    /// showing that item.
    func togglePreview() {
        guard let ref = focusedItem() else { return }
        if QuickLookController.shared.isVisible,
           case .success(let url) = engine.itemURL(ref.path, resultID: ref.resultID),
           QuickLookController.shared.currentURL == url {
            QuickLookController.shared.close()
            return
        }
        perform(.preview, on: ref)
    }
}

/// Quick Look panel owner. One shared panel, as the system expects. The
/// main window stays key so Up/Down/Space keep working while it is open; keys
/// that reach the panel are forwarded to the same router.
@MainActor
final class QuickLookController: NSObject, QLPreviewPanelDataSource, QLPreviewPanelDelegate {
    static let shared = QuickLookController()
    weak var model: AppModel?
    private(set) var currentURL: URL?

    var isVisible: Bool { QLPreviewPanel.sharedPreviewPanelExists() && QLPreviewPanel.shared().isVisible }

    var panelWindowNumber: Int? { isVisible ? QLPreviewPanel.shared().windowNumber : nil }

    func show(_ url: URL) {
        currentURL = url
        let panel = QLPreviewPanel.shared()!
        panel.dataSource = self
        panel.delegate = self
        panel.reloadData()
        panel.orderFront(nil)
    }

    func close() {
        if QLPreviewPanel.sharedPreviewPanelExists() { QLPreviewPanel.shared().orderOut(nil) }
        currentURL = nil
    }

    nonisolated func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int {
        MainActor.assumeIsolated { currentURL == nil ? 0 : 1 }
    }

    nonisolated func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
        MainActor.assumeIsolated { currentURL as NSURL? }
    }

    nonisolated func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
        guard event.type == .keyDown else { return false }
        return MainActor.assumeIsolated { KeyRouter.handle(event, model: model) }
    }
}
