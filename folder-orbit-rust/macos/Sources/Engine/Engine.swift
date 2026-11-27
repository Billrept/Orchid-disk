// Swift wrapper over the Rust engine's C ABI (orbit-ffi). It adds no scanning,
// accounting, navigation or action rules: every decision is made in Rust.
// Use one Engine from the main thread only.

import COrbit
import Foundation

/// An item address: child indices from the scan root. Identity is the index
/// path, never the display name.
typealias ItemPath = [UInt64]

enum EngineStatus: UInt32 {
    case idle = 0, scanning, finished, failed, cancelled, invalidated
}

/// Result codes that mean "refused, nothing happened".
enum EngineError: Int32, Error {
    case busy = 1, nothingSelected = 2, volumeGone = 3, blocked = 4, badArgument = 5
    case staleResult = -1, stalePath = -2, notApplicable = -3, missingPath = -4

    var message: String {
        switch self {
        case .busy: return "A scan is already running."
        case .nothingSelected: return "Select a disk first."
        case .volumeGone: return "The selected disk is no longer available."
        case .blocked: return "This disk cannot be scanned as a whole."
        case .badArgument: return "That request was not valid."
        case .staleResult: return "The scan result changed, so this menu was discarded."
        case .stalePath: return "That item is no longer part of the current result."
        case .notApplicable: return "That action does not apply to this item."
        case .missingPath: return "That item is no longer on disk."
        }
    }
}

struct VolumeEntry: Identifiable, Equatable {
    var id: Int { index }
    let index: Int
    let name: String
    let detail: String
    let kind: UInt8
    let capacity: UInt64?
    let available: UInt64?
    let readOnly: Bool
    let selected: Bool
    let canScan: Bool
    let blockReason: String?
    /// True when Scan walks the verified Data volume of the startup disk.
    let scansDataVolume: Bool
}

/// What a size means. Disk Usage is the default; Logical Size is the option.
enum SizeMetric: UInt32, CaseIterable, Identifiable {
    case diskUsage = 0, logicalSize = 1

    var id: UInt32 { rawValue }

    var name: String {
        guard let p = orbit_size_metric_name(rawValue) else { return "" }
        defer { orbit_string_free(p) }
        return String(cString: p)
    }

    var explanation: String {
        guard let p = orbit_size_explanation(rawValue) else { return "" }
        defer { orbit_string_free(p) }
        return String(cString: p)
    }
}

struct ScanSummary: Equatable {
    /// File lengths, every hard link counted.
    var logicalBytes: UInt64 = 0
    /// `st_blocks x 512`, each hard-linked file once. Not reclaimable space.
    var allocatedBytes: UInt64 = 0
    /// The total in `EngineState.metric`: what the chart and list add up to.
    var presentedBytes: UInt64 = 0
    var regularFiles: UInt64 = 0
    var directories: UInt64 = 0
    var policySkips: UInt64 = 0
    var unreadable: UInt64 = 0
    var complete = true
}

struct EngineState: Equatable {
    var status: EngineStatus = .idle
    /// The size metric shown, and used by the next scan.
    var metric: SizeMetric = .diskUsage
    var scanID: UInt64 = 0
    /// Nonzero while the session holds a report, even during a newer scan.
    /// Also changes when the metric is switched, which re-sorts the report.
    var resultID: UInt64 = 0
    var hasReport = false
    /// The screen the engine's history is on.
    var showsReport = false
    var canBack = false
    var canForward = false
    var hasProgress = false
    var entriesVisited: UInt64 = 0
    var bytesCounted: UInt64 = 0
    var summary = ScanSummary()
}

enum CrumbRole: Int32 {
    case context = 0, scanRoot = 1, folder = 2
}

struct Crumb: Equatable {
    let index: Int
    let label: String
    let role: CrumbRole
}

enum IssueKind: Int32 {
    case unreadable = 0, symlink, otherFilesystem, specialFile

    /// Unreadable entries make the result incomplete; skips are policy.
    var makesIncomplete: Bool { self == .unreadable }
}

struct IssueEntry: Equatable, Identifiable {
    var id: Int { index }
    let index: Int
    let kind: IssueKind
    let reason: String
    /// Shown path (the backing Data prefix hidden); the exact bytes stay in Rust.
    let displayPath: String
}

struct IssueSummary: Equatable {
    var available = false
    var unreadable: UInt64 = 0
    var symlinks: UInt64 = 0
    var otherFilesystems: UInt64 = 0
    var specialFiles: UInt64 = 0
    var unreadableListed: UInt64 = 0
    var skippedListed: UInt64 = 0
    var unreadableTruncated = false
    var skippedTruncated = false
    var incomplete = false
    var entries: [IssueEntry] = []

    var skipped: UInt64 { symlinks + otherFilesystems + specialFiles }
    var total: UInt64 { unreadable + skipped }
}

struct Viewport: Equatable {
    var scale = 1.0
    var tx = 0.0
    var ty = 0.0
    var isZoomed: Bool { scale > 1.000_000_001 }
}

struct ChartInfo: Equatable {
    var available = false
    var drillLength = 0
    var rankedCount = 0
    var cursor: Int? = nil
    var drillSize: UInt64 = 0
}

struct RowInfo {
    let childIndex: UInt64
    let index: Int
    let name: String
    let size: UInt64
    let fraction: Double
    let isDirectory: Bool
    let incomplete: Bool
    let selected: Bool
}

struct SegmentInfo {
    let start: Double
    let end: Double
    let depth: Int
    /// The child of the drill root this segment descends from, or nil for the centre.
    let branch: Int?
    let size: UInt64
    let isDirectory: Bool
    let incomplete: Bool
    let selected: Bool
}

enum ItemAction: UInt32, CaseIterable {
    case expand = 0, preview, showInFinder, openInTerminal, moveToCollector
}

enum Navigation: UInt32 {
    case up = 0, down, drillIn, drillOut
}

final class Engine {
    private let app: OpaquePointer

    init?() {
        guard let handle = orbit_app_new() else { return nil }
        app = handle
    }

    deinit { orbit_app_free(app) }

    // MARK: strings and buffers

    private func take(_ pointer: UnsafeMutablePointer<CChar>?) -> String? {
        guard let pointer else { return nil }
        defer { orbit_string_free(pointer) }
        return String(cString: pointer)
    }

    static var version: String {
        guard let p = orbit_version() else { return "?" }
        defer { orbit_string_free(p) }
        return String(cString: p)
    }

    static func formatBytes(_ bytes: UInt64) -> String {
        guard let p = orbit_format_bytes(bytes) else { return "\(bytes) bytes" }
        defer { orbit_string_free(p) }
        return String(cString: p)
    }

    static func ringWidth(maxRadius: Double, maxDepth: Int) -> Double {
        Double(orbit_ring_width(Float(maxRadius), UInt32(maxDepth)))
    }

    private func bytes(_ call: (UnsafeMutablePointer<UInt8>, Int) -> Int64) -> Result<[UInt8], EngineError> {
        var buffer = [UInt8](repeating: 0, count: 1024)
        for _ in 0..<2 {
            let n = buffer.withUnsafeMutableBufferPointer { call($0.baseAddress!, $0.count) }
            if n < 0 { return .failure(EngineError(rawValue: Int32(n)) ?? .badArgument) }
            if Int(n) <= buffer.count { return .success(Array(buffer.prefix(Int(n)))) }
            buffer = [UInt8](repeating: 0, count: Int(n))
        }
        return .failure(.badArgument)
    }

    // MARK: volumes

    func refresh() { orbit_refresh(app) }

    func volumes() -> [VolumeEntry] {
        (0..<orbit_volume_count(app)).compactMap { i in
            var info = OrbitVolume()
            guard orbit_volume_info(app, i, &info) == 0 else { return nil }
            return VolumeEntry(
                index: Int(i),
                name: take(orbit_volume_name(app, i)) ?? "Volume",
                detail: take(orbit_volume_detail(app, i)) ?? "",
                kind: info.kind,
                capacity: info.has_capacity != 0 ? info.capacity : nil,
                available: info.has_available != 0 ? info.available : nil,
                readOnly: info.read_only != 0,
                selected: info.selected != 0,
                canScan: info.can_scan != 0,
                blockReason: take(orbit_volume_block_reason(app, i)),
                scansDataVolume: info.scans_data_volume != 0)
        }
    }

    func selectVolume(_ index: Int?) {
        orbit_select_volume(app, index.map { UInt64($0) } ?? UInt64.max)
    }

    // MARK: scanning

    /// The Scan button. Never called except from a user action.
    func scanSelected() -> EngineError? {
        var id: UInt64 = 0
        let code = orbit_scan_selected(app, &id)
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    /// Scans a folder the user confirmed in the open panel.
    func scanFolder(_ url: URL) -> EngineError? {
        let path = Array(url.path(percentEncoded: false).utf8)
        let bytes = url.withUnsafeFileSystemRepresentation { p -> [UInt8] in
            guard let p else { return path }
            return Array(UnsafeBufferPointer(start: UnsafeRawPointer(p).assumingMemoryBound(to: UInt8.self),
                                             count: strlen(p)))
        }
        var id: UInt64 = 0
        let code = bytes.withUnsafeBufferPointer { orbit_scan_folder(app, $0.baseAddress, $0.count, &id) }
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    var canChooseFolder: Bool { orbit_can_choose_folder(app) != 0 }
    var canScan: EngineError? {
        let code = orbit_can_scan(app)
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    func cancel() { orbit_cancel(app) }

    var metric: SizeMetric { SizeMetric(rawValue: orbit_size_metric(app)) ?? .diskUsage }

    /// Never scans. A retained report is shown again in the new metric, with
    /// its drill and selection reset and its result ID changed.
    func setMetric(_ metric: SizeMetric) {
        _ = orbit_set_size_metric(app, metric.rawValue)
    }

    func poll() -> EngineState {
        var raw = OrbitState()
        _ = orbit_poll(app, &raw)
        return EngineState(
            status: EngineStatus(rawValue: raw.status) ?? .idle,
            metric: SizeMetric(rawValue: orbit_size_metric(app)) ?? .diskUsage,
            scanID: raw.scan_id,
            resultID: raw.result_id,
            hasReport: raw.has_report != 0,
            showsReport: raw.screen != 0,
            canBack: raw.can_back != 0,
            canForward: raw.can_forward != 0,
            hasProgress: raw.has_progress != 0,
            entriesVisited: raw.entries_visited,
            bytesCounted: raw.bytes_counted,
            summary: ScanSummary(
                logicalBytes: raw.logical_bytes, allocatedBytes: raw.allocated_bytes,
                presentedBytes: raw.presented_bytes, regularFiles: raw.regular_files,
                directories: raw.directories, policySkips: raw.policy_skips,
                unreadable: raw.unreadable, complete: raw.complete != 0))
    }

    var targetLabel: String { take(orbit_target_label(app)) ?? "" }
    var failureMessage: String? { take(orbit_failure_message(app)) }

    // MARK: chart and list

    func chart() -> ChartInfo {
        var raw = OrbitChart()
        guard orbit_chart_info(app, &raw) == 0, raw.available != 0 else { return ChartInfo() }
        return ChartInfo(available: true, drillLength: Int(raw.drill_len), rankedCount: Int(raw.ranked_len),
                         cursor: raw.cursor >= 0 ? Int(raw.cursor) : nil, drillSize: raw.drill_size)
    }

    func drillPath() -> ItemPath {
        var out = [UInt64](repeating: 0, count: 64)
        let n = Int(orbit_drill_path(app, &out, out.count))
        if n > out.count {
            out = [UInt64](repeating: 0, count: n)
            _ = orbit_drill_path(app, &out, out.count)
        }
        return n > 0 ? Array(out.prefix(n)) : []
    }

    func selectedPath() -> ItemPath? {
        var out = [UInt64](repeating: 0, count: 64)
        let n = Int(orbit_selected_path(app, &out, out.count))
        if n < 0 { return nil }
        if n > out.count {
            out = [UInt64](repeating: 0, count: n)
            _ = orbit_selected_path(app, &out, out.count)
        }
        return Array(out.prefix(n))
    }

    /// Breadcrumbs: context above the scan root, the scan root, then drilled folders.
    func crumbs() -> [Crumb] {
        (0..<orbit_crumbs_build(app)).compactMap { i in
            guard let role = CrumbRole(rawValue: orbit_crumb_info(app, i)) else { return nil }
            return Crumb(index: Int(i), label: take(orbit_crumb_label(app, i)) ?? "", role: role)
        }
    }

    /// Clicking a crumb. Context crumbs are refused; nothing here scans.
    func goToCrumb(_ index: Int) -> EngineError? {
        let code = orbit_crumb_go(app, UInt64(index))
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    func goBack() { orbit_go_back(app) }
    func goForward() { orbit_go_forward(app) }
    func showPicker() { orbit_show_picker(app) }
    func showReport() -> Bool { orbit_show_report(app) == 0 }
    var reportLabel: String? { take(orbit_report_label(app)) }

    func row(_ index: Int) -> RowInfo? {
        var raw = OrbitRow()
        guard orbit_row_info(app, UInt64(index), &raw) == 0 else { return nil }
        return RowInfo(childIndex: raw.child_index, index: index, name: take(orbit_row_name(app, UInt64(index))) ?? "",
                       size: raw.size, fraction: raw.fraction, isDirectory: raw.is_dir != 0,
                       incomplete: raw.incomplete != 0, selected: raw.selected != 0)
    }

    func rowPath(_ index: Int) -> ItemPath? {
        guard index >= 0, let row = row(index) else { return nil }
        return drillPath() + [row.childIndex]
    }

    /// Lays the chart out for a circle of `fitRadius` points and returns the
    /// arcs that are shown. Tiny and zero-byte items have no arc here; they
    /// stay in the list. The result does not depend on zoom.
    func layout(fitRadius: Double) -> [SegmentInfo] {
        (0..<orbit_layout_build(app, fitRadius)).compactMap { i in
            var raw = OrbitSegment()
            guard orbit_segment_info(app, i, &raw) == 0 else { return nil }
            return SegmentInfo(start: raw.start, end: raw.end, depth: Int(raw.depth),
                               branch: raw.branch == 0xFFFF_FFFF ? nil : Int(raw.branch),
                               size: raw.size, isDirectory: raw.is_dir != 0,
                               incomplete: raw.incomplete != 0, selected: raw.selected != 0)
        }
    }

    var layoutRingWidth: Double { orbit_layout_ring_width(app) }
    static var minArcPoints: Double { orbit_min_arc_px() }

    /// Hit test of a screen point relative to the view centre, through the
    /// engine's own zoom/pan and layout. The view draws with the same transform.
    func hitTest(x: Double, y: Double) -> ItemPath? {
        var out = [UInt64](repeating: 0, count: 64)
        let n = Int(orbit_hit_test(app, x, y, &out, out.count))
        if n < 0 { return nil }
        if n > out.count {
            out = [UInt64](repeating: 0, count: n)
            // Never return a truncated (ancestor) path: re-query with room for all of it.
            guard Int(orbit_hit_test(app, x, y, &out, out.count)) == n else { return nil }
        }
        return Array(out.prefix(n))
    }

    var viewport: Viewport {
        var raw = [Double](repeating: 0, count: 3)
        guard orbit_viewport(app, &raw) == 0 else { return Viewport() }
        return Viewport(scale: raw[0], tx: raw[1], ty: raw[2])
    }

    func zoom(aboutX x: Double, y: Double, factor: Double) { orbit_zoom_about(app, x, y, factor) }
    func pan(dx: Double, dy: Double) { orbit_pan(app, dx, dy) }
    func resetZoom() { orbit_reset_zoom(app) }

    // MARK: scan issues

    func issues() -> IssueSummary {
        var raw = OrbitIssues()
        guard orbit_issues_build(app, &raw) == 0, raw.available != 0 else { return IssueSummary() }
        var summary = IssueSummary(
            available: true, unreadable: raw.unreadable, symlinks: raw.symlinks,
            otherFilesystems: raw.other_filesystems, specialFiles: raw.special_files,
            unreadableListed: raw.unreadable_listed, skippedListed: raw.skipped_listed,
            unreadableTruncated: raw.unreadable_truncated != 0, skippedTruncated: raw.skipped_truncated != 0,
            incomplete: raw.incomplete != 0)
        let listed = Int(raw.unreadable_listed + raw.skipped_listed)
        summary.entries = (0..<listed).compactMap { i in
            guard let kind = IssueKind(rawValue: orbit_issue_info(app, UInt64(i))) else { return nil }
            let raw = bytes { buf, cap in orbit_issue_path(app, UInt64(i), buf, cap) }
            let shown: String
            if case .success(let b) = raw {
                shown = b.withUnsafeBufferPointer {
                    take(orbit_display_path(app, $0.baseAddress, $0.count)) ?? String(decoding: b, as: UTF8.self)
                }
            } else {
                shown = ""
            }
            return IssueEntry(index: i, kind: kind, reason: take(orbit_issue_reason(app, UInt64(i))) ?? "",
                              displayPath: shown)
        }
        return summary
    }

    /// Selects exactly this item (no toggle) and focuses its list row.
    func select(_ path: ItemPath, resultID: UInt64) -> EngineError? {
        if selectedPath() == path { return nil }
        let code = path.withUnsafeBufferPointer { orbit_select_path(app, resultID, $0.baseAddress, $0.count) }
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    func drill(to path: ItemPath, resultID: UInt64) -> EngineError? {
        let code = path.withUnsafeBufferPointer { orbit_drill_to(app, resultID, $0.baseAddress, $0.count) }
        return code == 0 ? nil : EngineError(rawValue: code)
    }

    @discardableResult
    func navigate(_ action: Navigation) -> Bool { orbit_navigate(app, action.rawValue) == 1 }

    // MARK: actions

    func actions(for path: ItemPath, resultID: UInt64) -> Result<[ItemAction], EngineError> {
        var out = [UInt32](repeating: 0, count: 8)
        let n = path.withUnsafeBufferPointer { orbit_actions_for(app, resultID, $0.baseAddress, $0.count, &out, out.count) }
        if n < 0 { return .failure(EngineError(rawValue: n) ?? .badArgument) }
        return .success(out.prefix(Int(n)).compactMap { ItemAction(rawValue: $0) })
    }

    static func label(_ action: ItemAction) -> String {
        guard let p = orbit_action_label(action.rawValue) else { return "" }
        defer { orbit_string_free(p) }
        return String(cString: p)
    }

    static func isEnabled(_ action: ItemAction) -> Bool { orbit_action_enabled(action.rawValue) != 0 }

    private func fileURL(_ result: Result<[UInt8], EngineError>) -> Result<URL, EngineError> {
        result.map { raw in
            var terminated = raw.map { CChar(bitPattern: $0) }
            terminated.append(0)
            return terminated.withUnsafeBufferPointer {
                URL(fileURLWithFileSystemRepresentation: $0.baseAddress!, isDirectory: false, relativeTo: nil)
            }
        }
    }

    /// The item's exact file URL (built from raw bytes; no text round trip).
    func itemURL(_ path: ItemPath, resultID: UInt64) -> Result<URL, EngineError> {
        fileURL(bytes { buf, cap in
            path.withUnsafeBufferPointer { orbit_item_path(app, resultID, $0.baseAddress, $0.count, buf, cap) }
        })
    }

    /// The folder Open in Terminal uses: a folder itself, a file's parent.
    func terminalURL(_ path: ItemPath, resultID: UInt64) -> Result<URL, EngineError> {
        fileURL(bytes { buf, cap in
            path.withUnsafeBufferPointer { orbit_terminal_path(app, resultID, $0.baseAddress, $0.count, buf, cap) }
        })
    }

    /// Re-checks result, path and disk presence just before an OS action.
    func verify(_ path: ItemPath, resultID: UInt64) -> EngineError? {
        let code = path.withUnsafeBufferPointer { orbit_item_exists(app, resultID, $0.baseAddress, $0.count) }
        return code == 0 ? nil : EngineError(rawValue: code)
    }
}
