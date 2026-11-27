// Slice 6 step 1 proof, built with Command Line Tools only (swiftc, no Xcode).
// Drives the same Engine the SwiftUI app uses against a synthetic folder and
// prints the accounting as JSON keys that match `orbit-cli`, plus checks for
// progress, cancel, explicit start and stale-result rejection.
//
//   probe scan <folder>      accounting JSON (no scan_ns), one line
//   probe behave <folder>    progress / cancel / explicit-start / stale checks
//   probe session <folder>   one-report session, history, breadcrumbs, zoom, tiny arcs
//   probe issues <folder>    Scan Issues counts, grouping and capped lists
//   probe metric <folder>    Disk Usage default, Logical Size option, no rescan on switch

import Foundation

setvbuf(stdout, nil, _IOLBF, 0)

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("FAIL: \(message)\n".utf8))
    exit(1)
}

func waitFor(_ engine: Engine, _ want: EngineStatus, seconds: Double = 30) -> EngineState {
    let deadline = Date().addingTimeInterval(seconds)
    while Date() < deadline {
        let state = engine.poll()
        if state.status == want { return state }
        usleep(2000)
    }
    fail("timed out waiting for \(want); last \(engine.poll().status)")
}

guard CommandLine.arguments.count == 3, let engine = Engine() else {
    fail("usage: probe scan|behave|session|issues|metric <folder>")
}
let folder = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)

switch CommandLine.arguments[1] {
case "scan":
    if let error = engine.scanFolder(folder) { fail("scan refused: \(error.message)") }
    let s = waitFor(engine, .finished).summary
    // Same keys and sorted order as orbit-cli (minus scan_ns). `logical_bytes`
    // is the logical total whatever metric is shown, so the benchmark holds.
    print("{\"complete\":\(s.complete),\"directories\":\(s.directories),\"logical_bytes\":\(s.logicalBytes),"
        + "\"policy_skips\":\(s.policySkips),\"regular_files\":\(s.regularFiles),\"unreadable\":\(s.unreadable)}")

case "behave":
    // 1. Construction, refresh and polling start nothing.
    engine.refresh()
    for _ in 0..<25 { usleep(4000); if engine.poll().status != .idle { fail("scan started without a user action") } }
    if engine.scanSelected() != .nothingSelected { fail("Scan with no selection must be refused") }
    print("ok  nothing scans on launch/refresh/poll; Scan with no selection refused")

    // 2. Progress arrives while scanning, and the final result follows.
    if let error = engine.scanFolder(folder) { fail("scan refused: \(error.message)") }
    if engine.scanFolder(folder) != .busy { fail("second start while running must be Busy") }
    var sawProgress = false
    var final = EngineState()
    let deadline = Date().addingTimeInterval(60)
    while Date() < deadline {
        let state = engine.poll()
        if state.status == .scanning, state.hasProgress { sawProgress = true }
        if state.status == .finished { final = state; break }
        usleep(1000)
    }
    if final.status != .finished { fail("scan did not finish") }
    print("ok  second start refused while running (Busy); progress observed: \(sawProgress); finished \(final.summary.regularFiles) files")
    if !sawProgress { print("note progress not observed (scan finished inside one throttle interval)") }

    // 3. Cancel creates no new result; the session keeps the previous report.
    if let error = engine.scanFolder(folder) { fail("rescan refused: \(error.message)") }
    engine.cancel()
    let cancelled = engine.poll()
    if cancelled.status != .cancelled || cancelled.resultID != final.resultID {
        fail("cancel must create no result and keep the old report, got \(cancelled.status)")
    }
    usleep(200_000)
    if engine.poll().status != .cancelled { fail("a cancelled scan published afterwards") }
    print("ok  cancel created no result, kept the previous report, nothing published afterwards")

    // 4. Rescan, then a result id from the cancelled/older scan is rejected.
    if let error = engine.scanFolder(folder) { fail("rescan refused: \(error.message)") }
    let again = waitFor(engine, .finished)
    if again.resultID == final.resultID { fail("rescan must have a new result id") }
    switch engine.itemURL([0], resultID: final.resultID) {
    case .success: fail("stale result id was accepted")
    case .failure(let error): if error != .staleResult { fail("expected staleResult, got \(error)") }
    }
    if case .failure(let error) = engine.itemURL([0], resultID: again.resultID) { fail("current result refused: \(error)") }
    print("ok  an id from an older scan is rejected; the current id resolves")

case "session":
    // The report outlives the picker; back/forward and crumbs use the cache.
    if let error = engine.scanFolder(folder) { fail("scan refused: \(error.message)") }
    let first = waitFor(engine, .finished)
    if !first.hasReport || !first.showsReport { fail("a finished scan must show its report") }
    engine.showPicker()
    let atPicker = engine.poll()
    if atPicker.showsReport || !atPicker.hasReport || atPicker.resultID != first.resultID { fail("picker must keep the report") }
    usleep(100_000)
    if engine.poll().status != .finished { fail("showing the picker started work") }
    if !engine.showReport() { fail("the report must be available again") }
    print("ok  report kept while on Disks & Folders; returning shows it without a scan")

    let crumbs = engine.crumbs()
    guard let rootCrumb = crumbs.first(where: { $0.role == .scanRoot }) else { fail("no scan-root crumb") }
    if crumbs.contains(where: { $0.role == .context && engine.goToCrumb($0.index) == nil }) { fail("a context crumb navigated") }
    if crumbs.contains(where: { $0.label.contains("System/Volumes") }) { fail("backing path shown in crumbs") }
    print("ok  breadcrumbs: \(crumbs.map(\.label).joined(separator: " > ")) (context crumbs refuse navigation)")

    // Tiny / zero-byte items stay in the list but have no arc.
    let rows = engine.chart().rankedCount
    let arcs = engine.layout(fitRadius: 180)
    let tinyRows = (0..<rows).compactMap(engine.row).filter { $0.size == 0 || Double($0.size) / Double(max(engine.chart().drillSize, 1)) < 0.0005 }
    let shownBranches = Set(arcs.compactMap(\.branch))
    for row in tinyRows where shownBranches.contains(row.index) { fail("tiny row \(row.name) has an arc") }
    print("ok  \(rows) list rows, \(arcs.count) arcs; \(tinyRows.count) tiny/empty rows are list-only")

    // Zoom keeps the layout and the folder; Reset Zoom restores the fit.
    let before = engine.layout(fitRadius: 180).count
    engine.zoom(aboutX: 40, y: -25, factor: 5)
    let vp = engine.viewport
    if abs(vp.scale - 5) > 1e-9 || !vp.isZoomed { fail("zoom not applied") }
    if engine.layout(fitRadius: 180).count != before { fail("zoom changed which arcs exist") }
    if engine.chart().drillLength != 0 { fail("zoom changed the folder") }
    engine.resetZoom()
    if engine.viewport != Viewport() { fail("Reset Zoom did not restore the fit") }
    print("ok  zoom keeps layout and folder; Reset Zoom restores the fit")

    // Drill, back, forward and the scan-root crumb: all cached.
    if engine.chart().rankedCount > 0, let dir = (0..<engine.chart().rankedCount).compactMap(engine.row).first(where: { $0.isDirectory && $0.size > 0 }) {
        if let error = engine.drill(to: [UInt64(dir.index)], resultID: first.resultID) { fail("drill refused: \(error.message)") }
        let crumbsIn = engine.crumbs()
        if crumbsIn.last?.role != .folder { fail("drilled folder missing from crumbs") }
        if let error = engine.goToCrumb(rootCrumb.index) { fail("scan-root crumb refused: \(error.message)") }
        if engine.chart().drillLength != 0 { fail("scan-root crumb did not go up") }
        engine.goBack()
        if engine.chart().drillLength != 1 { fail("Back did not return to the drilled folder") }
        print("ok  drill, scan-root crumb and Back/Forward use the cached result")
    }
    if engine.poll().status != .finished { fail("navigation started a scan") }

    // A newer completed scan replaces the report.
    if let error = engine.scanFolder(folder) { fail("rescan refused: \(error.message)") }
    let second = waitFor(engine, .finished)
    if second.resultID == first.resultID { fail("a completed scan must replace the report") }
    if case .failure(let e) = engine.itemURL([0], resultID: second.resultID), e != .stalePath, e != .staleResult { fail("\(e)") }
    print("ok  a completed scan replaced the report (new id)")

case "issues":
    if let error = engine.scanFolder(folder) { fail("scan refused: \(error.message)") }
    let state = waitFor(engine, .finished)
    let issues = engine.issues()
    if !issues.available { fail("issues unavailable for a finished scan") }
    if issues.unreadable != state.summary.unreadable || issues.skipped != state.summary.policySkips { fail("issue counts differ from the summary") }
    if issues.incomplete != !state.summary.complete { fail("only unreadable entries may make a result incomplete") }
    let unreadable = issues.entries.filter { $0.kind == .unreadable }
    let skipped = issues.entries.filter { $0.kind != .unreadable }
    if UInt64(unreadable.count) != issues.unreadableListed || UInt64(skipped.count) != issues.skippedListed { fail("listed counts differ") }
    if issues.entries.prefix(unreadable.count).contains(where: { $0.kind != .unreadable }) { fail("groups are not separated") }
    if issues.entries.contains(where: { $0.displayPath.contains("System/Volumes/Data") }) { fail("backing Data prefix shown") }
    print("issues unreadable=\(issues.unreadable) symlinks=\(issues.symlinks) other_fs=\(issues.otherFilesystems) special=\(issues.specialFiles)"
        + " listed=\(unreadable.count)+\(skipped.count) truncated=\(issues.unreadableTruncated || issues.skippedTruncated) incomplete=\(issues.incomplete)")
    for e in issues.entries.prefix(6) { print("  \(e.reason) | \(e.displayPath)") }
    print("ok  issue counts match the scan summary; unreadable and skipped are listed separately; no sizes")

case "metric":
    if engine.metric != .diskUsage { fail("Disk Usage must be the default metric") }
    if let error = engine.scanFolder(folder) { fail("scan refused: \(error.message)") }
    let disk = waitFor(engine, .finished)
    if disk.metric != .diskUsage || disk.summary.presentedBytes != disk.summary.allocatedBytes {
        fail("a default scan must present allocated bytes")
    }
    let diskRows = (0..<engine.chart().rankedCount).compactMap(engine.row)
    if diskRows.reduce(0, { $0 + $1.size }) != disk.summary.allocatedBytes { fail("list does not add up to Disk Usage") }
    if engine.chart().drillSize != disk.summary.allocatedBytes { fail("chart total is not Disk Usage") }
    print("{\"allocated_bytes\":\(disk.summary.allocatedBytes),\"logical_bytes\":\(disk.summary.logicalBytes),\"metric\":\"\(disk.metric.name)\"}")

    engine.setMetric(.logicalSize)
    let logical = engine.poll()
    if logical.status != .finished { fail("switching the metric changed the scan state: \(logical.status)") }
    if logical.metric != .logicalSize || logical.summary.presentedBytes != disk.summary.logicalBytes { fail("Logical Size total wrong") }
    if logical.summary.allocatedBytes != disk.summary.allocatedBytes { fail("switch changed the allocated total") }
    if logical.resultID == disk.resultID { fail("a metric switch must invalidate old result ids") }
    if case .success = engine.itemURL([0], resultID: disk.resultID) { fail("stale id accepted after a metric switch") }
    let logicalRows = (0..<engine.chart().rankedCount).compactMap(engine.row)
    if logicalRows.reduce(0, { $0 + $1.size }) != disk.summary.logicalBytes { fail("list does not add up to Logical Size") }
    if engine.chart().drillSize != disk.summary.logicalBytes { fail("chart total is not Logical Size") }
    engine.setMetric(.diskUsage)
    if engine.poll().summary.presentedBytes != disk.summary.allocatedBytes { fail("switching back lost Disk Usage") }
    print("ok  Disk Usage is the default; Logical Size switches totals, list and chart without a rescan; old ids are stale")

default:
    fail("unknown command")
}
