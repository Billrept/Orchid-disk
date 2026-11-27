// Main window: Disks & Folders, and the chart room for the current report.
//
// Layout follows Carbon's 8 px mini unit and productive type sizes. Text uses
// $text-primary/$text-secondary, surfaces use $layer, and focus uses the
// $focus color via the system focus ring. Carbon's breadcrumb guidance
// (current page is not a link; levels are reached by Tab and activated by
// Enter) is applied to the title-bar crumbs. There is no in-content app
// header: back/forward and the crumbs live in the native toolbar.
//
// Nothing here starts a scan except the per-disk Scan button and a confirmed
// folder from the open panel.

import AppKit
import SwiftUI

struct ContentView: View {
    @ObservedObject var model: AppModel

    private var showsChartRoom: Bool { model.state.showsReport && model.chart.available }

    var body: some View {
        Group {
            if showsChartRoom {
                ChartRoom(model: model)
            } else {
                DisksAndFolders(model: model)
            }
        }
        .background(Color(Carbon.background))
        .frame(minWidth: 860, minHeight: 560)
        .toolbar {
            ToolbarItemGroup(placement: .navigation) {
                Button { model.goBack() } label: { Image(systemName: "chevron.left") }
                    .disabled(!model.state.canBack)
                    .help("Back")
                    .accessibilityLabel("Back")
                    .accessibilityIdentifier("back")
                Button { model.goForward() } label: { Image(systemName: "chevron.right") }
                    .disabled(!model.state.canForward)
                    .help("Forward")
                    .accessibilityLabel("Forward")
                    .accessibilityIdentifier("forward")
                TitleCrumbs(model: model, showsChartRoom: showsChartRoom)
            }
            ToolbarItem(placement: .primaryAction) {
                MetricPicker(model: model)
            }
        }
    }
}

// MARK: - size metric

/// Disk Usage (default) or Logical Size. Switching re-presents the current
/// result; it never scans. Disabled while a scan runs so the live progress
/// total and the finished result use the same metric.
struct MetricPicker: View {
    @ObservedObject var model: AppModel

    var body: some View {
        Picker("Size", selection: Binding(
            get: { model.state.metric },
            set: { model.setMetric($0) })
        ) {
            ForEach(SizeMetric.allCases) { metric in
                Text(metric.name).tag(metric)
            }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .frame(width: 230)
        .disabled(model.state.status == .scanning)
        .help(model.state.metric.explanation)
        .accessibilityLabel("Size metric")
        .accessibilityIdentifier("size-metric")
    }
}

// MARK: - title-bar breadcrumbs

struct TitleCrumbs: View {
    @ObservedObject var model: AppModel
    let showsChartRoom: Bool

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: Space.s02) {
                if showsChartRoom {
                    Button("Disks & Folders") { model.showPicker() }
                        .buttonStyle(.plain)
                        .foregroundStyle(Color(Carbon.interactive))
                        .accessibilityIdentifier("crumb-disks")
                    separator
                    ForEach(Array(model.crumbs.enumerated()), id: \.offset) { position, crumb in
                        if position > 0 { separator }
                        CrumbView(crumb: crumb, isLast: position == model.crumbs.count - 1) {
                            model.goToCrumb(crumb)
                        }
                    }
                } else {
                    Text("Disks & Folders").fontWeight(.semibold)
                        .foregroundStyle(Color(Carbon.textPrimary))
                }
            }
            .font(.system(size: 13))
            .padding(.horizontal, Space.s03)
        }
        .frame(minWidth: 240, idealWidth: 560, maxWidth: 720)
    }

    private var separator: some View {
        Image(systemName: "chevron.right").font(.system(size: 9))
            .foregroundStyle(Color(Carbon.textSecondary)).accessibilityHidden(true)
    }
}

struct CrumbView: View {
    let crumb: Crumb
    let isLast: Bool
    let action: () -> Void

    var body: some View {
        switch crumb.role {
        case .context:
            // Above the scan root: shown for orientation only, never a link.
            Text(crumb.label).foregroundStyle(Color(Carbon.textDisabled))
                .accessibilityLabel("\(crumb.label), outside the scan")
        case .scanRoot, .folder:
            HStack(spacing: Space.s01) {
                if crumb.role == .scanRoot {
                    Image(systemName: "scope").font(.system(size: 10))
                        .foregroundStyle(Color(Carbon.textSecondary)).accessibilityHidden(true)
                }
                if isLast {
                    Text(crumb.label).fontWeight(.semibold).foregroundStyle(Color(Carbon.textPrimary))
                } else {
                    Button(crumb.label, action: action).buttonStyle(.plain)
                        .foregroundStyle(Color(Carbon.interactive))
                }
            }
            .help(crumb.role == .scanRoot ? "Scan root" : crumb.label)
            .accessibilityLabel(crumb.role == .scanRoot ? "\(crumb.label), scan root" : crumb.label)
        }
    }
}

// MARK: - Disks & Folders

struct DisksAndFolders: View {
    @ObservedObject var model: AppModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.s05) {
                Text("Read-only. Nothing is scanned until you press Scan or confirm a folder.")
                    .font(.system(size: 14)).foregroundStyle(Color(Carbon.textSecondary))

                if model.state.hasReport { CurrentResultRow(model: model) }

                VStack(spacing: Space.s01) {
                    if model.volumes.isEmpty {
                        Text("No local disks found.").foregroundStyle(Color(Carbon.textSecondary))
                            .padding(Space.s05)
                    }
                    ForEach(model.volumes) { volume in
                        DiskRow(model: model, volume: volume)
                    }
                }

                HStack(spacing: Space.s04) {
                    Button("Choose Folder…") { model.chooseFolder() }
                        .disabled(!model.canChooseFolder)
                        .accessibilityIdentifier("choose-folder")
                    Text("Scan one folder instead of a disk.")
                        .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                }

                StatusPanel(model: model)
            }
            .padding(Space.s06)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
    }
}

/// The retained report, reachable from the picker without scanning again.
struct CurrentResultRow: View {
    @ObservedObject var model: AppModel

    var body: some View {
        HStack(spacing: Space.s04) {
            Image(systemName: "chart.pie").font(.system(size: 18))
                .foregroundStyle(Color(Carbon.textSecondary)).frame(width: 24)
            VStack(alignment: .leading, spacing: Space.s01) {
                Text("Current result: \(model.reportLabel)").font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Color(Carbon.textPrimary))
                Text("\(model.state.metric.name) \(Engine.formatBytes(model.state.summary.presentedBytes)). It stays until a new scan completes.")
                    .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
            }
            Spacer()
            Button("Open Result") { model.showReport() }
                .accessibilityIdentifier("open-result")
        }
        .padding(Space.s04)
        .background(Color(Carbon.layer))
    }
}

/// Pressed-state feedback through ButtonStyle. SwiftUI's `.onHover` crashed
/// inside NSHostingView.mouseEntered on macOS 27.3 (found by the live check),
/// so hover colouring is not used; Carbon's $layer-hover is applied while pressed.
struct DiskRowStyle: ButtonStyle {
    let selected: Bool

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(Color(selected ? Carbon.layerSelected : (configuration.isPressed ? Carbon.layerHover : Carbon.layer)))
            .overlay(alignment: .leading) {
                if selected { Rectangle().fill(Color(Carbon.focus)).frame(width: 3) }
            }
    }
}

struct DiskRow: View {
    @ObservedObject var model: AppModel
    let volume: VolumeEntry

    private var capacityText: String {
        guard let total = volume.capacity, let free = volume.available else { return "capacity unknown" }
        return "\(Engine.formatBytes(free)) free of \(Engine.formatBytes(total))"
    }

    private var icon: String {
        switch volume.kind {
        case 0: return "internaldrive.fill"
        case 1: return "internaldrive"
        case 2: return "externaldrive"
        case 3: return "opticaldiscdrive"
        default: return "externaldrive.badge.questionmark"
        }
    }

    /// The startup disk scans only its verified Data volume, and says so.
    private var scanTitle: String {
        volume.scansDataVolume ? "Scan “\(volume.name) — Data”" : "Scan"
    }

    private var scanning: Bool { model.state.status == .scanning }

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            Button { model.selectVolume(volume.selected ? nil : volume.index) } label: {
                HStack(alignment: .top, spacing: Space.s04) {
                    Image(systemName: icon).font(.system(size: 18))
                        .foregroundStyle(Color(Carbon.textSecondary)).frame(width: 24)
                    VStack(alignment: .leading, spacing: Space.s01) {
                        Text(volume.name).font(.system(size: 14, weight: volume.selected ? .semibold : .regular))
                            .foregroundStyle(Color(Carbon.textPrimary))
                        Text(volume.detail + (volume.readOnly ? " · read-only" : ""))
                            .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                        // Capacity and free space are the OS's numbers, separate from any scan total.
                        Text(capacityText).font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                        if let total = volume.capacity, let free = volume.available, total > 0 {
                            ProgressView(value: Double(total - min(free, total)), total: Double(total))
                                .progressViewStyle(.linear).tint(Color(Carbon.interactive))
                                .accessibilityLabel("Used space")
                        }
                        if let reason = volume.blockReason {
                            Label(reason, systemImage: "exclamationmark.circle")
                                .font(.system(size: 12)).foregroundStyle(Color(Carbon.supportWarning))
                                .fixedSize(horizontal: false, vertical: true)
                                .accessibilityIdentifier("block-reason")
                        } else if volume.scansDataVolume {
                            Text("Scans the writable Data volume only (where your files live), not the sealed system volume.")
                                .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    Spacer(minLength: 0)
                }
                .padding(Space.s04)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(DiskRowStyle(selected: volume.selected))
            .accessibilityLabel("\(volume.name), \(volume.detail), \(capacityText)\(volume.selected ? ", selected" : "")")
            .accessibilityAddTraits(volume.selected ? .isSelected : [])

            Button(scanTitle) { model.scan(volume) }
                .buttonStyle(.borderedProminent)
                .disabled(!volume.canScan || scanning)
                .padding(Space.s04)
                .accessibilityIdentifier("scan-\(volume.index)")
        }
        .background(Color(Carbon.layer))
    }
}

// MARK: - status

struct ScanProgress: View {
    @ObservedObject var model: AppModel

    var body: some View {
        HStack(spacing: Space.s03) {
            ProgressView().controlSize(.small)
            VStack(alignment: .leading, spacing: Space.s01) {
                Text("Scanning \(model.targetLabel)…").fontWeight(.semibold)
                if model.state.hasProgress {
                    Text("\(model.state.entriesVisited) items examined, \(Engine.formatBytes(model.state.bytesCounted)) counted so far")
                        .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                } else {
                    Text("Starting…").font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                }
            }
            Spacer()
            Button("Cancel") { model.cancel() }
                .keyboardShortcut(.cancelAction)
                .accessibilityIdentifier("cancel")
        }
    }
}

struct StatusPanel: View {
    @ObservedObject var model: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s03) {
            switch model.state.status {
            case .idle, .finished:
                EmptyView()
            case .scanning:
                ScanProgress(model: model)
            case .failed:
                Label("Could not scan \(model.targetLabel): \(model.failure ?? "unknown error")",
                      systemImage: "xmark.octagon").foregroundStyle(Color(Carbon.supportError))
            case .cancelled:
                Text(model.state.hasReport
                     ? "Scan of \(model.targetLabel) cancelled. No new result was made; the earlier result is unchanged."
                     : "Scan of \(model.targetLabel) cancelled. No result was kept.")
                    .foregroundStyle(Color(Carbon.textSecondary))
            case .invalidated:
                Label("\(model.targetLabel) is no longer available, so its scan was discarded.",
                      systemImage: "exclamationmark.triangle").foregroundStyle(Color(Carbon.supportWarning))
            }
            if let notice = model.notice {
                Label(notice, systemImage: "info.circle").foregroundStyle(Color(Carbon.supportWarning))
                    .accessibilityIdentifier("notice")
            }
        }
        .font(.system(size: 14))
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("status")
    }
}

// MARK: - chart room

struct ChartRoom: View {
    @ObservedObject var model: AppModel

    var body: some View {
        HStack(spacing: 0) {
            SunburstRepresentable(model: model)
                .frame(minWidth: 380, maxWidth: .infinity, maxHeight: .infinity)
                .overlay(alignment: .topTrailing) {
                    if model.viewport.isZoomed {
                        Button("Reset Zoom") { model.resetZoom() }
                            .keyboardShortcut("0", modifiers: .command)
                            .padding(Space.s04)
                            .accessibilityIdentifier("reset-zoom")
                    }
                }
            Divider()
            SidePanel(model: model)
                .frame(minWidth: 320, idealWidth: 360, maxWidth: 420, maxHeight: .infinity)
        }
        .sheet(isPresented: $model.showIssues) {
            ScanIssuesSheet(model: model)
        }
    }
}

struct SidePanel: View {
    @ObservedObject var model: AppModel

    private var title: String { model.crumbs.last?.label ?? model.reportLabel }

    var body: some View {
        VStack(spacing: 0) {
            HStack(alignment: .firstTextBaseline) {
                Text(title).font(.system(size: 20, weight: .semibold)).lineLimit(1)
                    .truncationMode(.middle).foregroundStyle(Color(Carbon.textPrimary))
                Spacer(minLength: Space.s03)
                Text(Engine.formatBytes(model.chart.drillSize)).font(.system(size: 20))
                    .foregroundStyle(Color(Carbon.textSecondary))
            }
            .padding(.horizontal, Space.s05).padding(.top, Space.s05).padding(.bottom, Space.s03)
            .accessibilityElement(children: .combine)

            RankedListRepresentable(model: model)

            if model.state.status == .scanning {
                Divider()
                ScanProgress(model: model).font(.system(size: 14)).padding(Space.s04)
            }
            Divider()
            IssuesSummaryRow(model: model)
            Text("\(model.state.metric.name). \(model.state.metric.explanation)")
                .font(.system(size: 11)).foregroundStyle(Color(Carbon.textSecondary))
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, Space.s05).padding(.bottom, Space.s04)
            if let notice = model.notice {
                Label(notice, systemImage: "info.circle").font(.system(size: 12))
                    .foregroundStyle(Color(Carbon.supportWarning))
                    .padding(.horizontal, Space.s05).padding(.bottom, Space.s04)
                    .accessibilityIdentifier("notice")
            }
        }
        .background(Color(Carbon.layer))
    }
}

/// Clickable Scan Issues summary for the current report.
struct IssuesSummaryRow: View {
    @ObservedObject var model: AppModel

    var body: some View {
        let issues = model.issues
        Button { model.openIssues() } label: {
            HStack(spacing: Space.s03) {
                Image(systemName: issues.incomplete ? "exclamationmark.triangle" : "checkmark.circle")
                    .foregroundStyle(Color(issues.incomplete ? Carbon.supportWarning : Carbon.textSecondary))
                VStack(alignment: .leading, spacing: Space.s01) {
                    Text("Scan Issues").font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Color(Carbon.textPrimary))
                    Text(summaryText(issues)).font(.system(size: 12))
                        .foregroundStyle(Color(Carbon.textSecondary))
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
                Image(systemName: "chevron.right").font(.system(size: 10))
                    .foregroundStyle(Color(Carbon.textSecondary))
            }
            .padding(.horizontal, Space.s05).padding(.vertical, Space.s03)
            .contentShape(Rectangle())
        }
        .buttonStyle(DiskRowStyle(selected: false))
        .accessibilityIdentifier("scan-issues")
        .accessibilityLabel("Scan Issues. \(summaryText(issues))")
    }

    private func summaryText(_ issues: IssueSummary) -> String {
        if issues.total == 0 { return "None recorded. Every item was read." }
        var parts: [String] = []
        if issues.unreadable > 0 { parts.append("\(issues.unreadable) unreadable (size is a lower bound)") }
        if issues.skipped > 0 { parts.append("\(issues.skipped) skipped by policy") }
        return parts.joined(separator: ", ")
    }
}

// MARK: - Scan Issues

struct ScanIssuesSheet: View {
    @ObservedObject var model: AppModel

    private var unreadable: [IssueEntry] { model.issues.entries.filter { $0.kind.makesIncomplete } }
    private var skipped: [IssueEntry] { model.issues.entries.filter { !$0.kind.makesIncomplete } }

    var body: some View {
        let issues = model.issues
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Scan Issues").font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(Color(Carbon.textPrimary))
                Spacer()
                Button("Done") { model.showIssues = false }
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("issues-done")
            }
            .padding(Space.s05)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: Space.s05) {
                    Text("\(model.reportLabel). No sizes are shown for these paths: skipped and unreadable items were not measured, and nothing here is reclaimable space. This view is read-only.")
                        .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                        .fixedSize(horizontal: false, vertical: true)

                    section(
                        title: "Unreadable — result is incomplete",
                        summary: "\(issues.unreadable) unreadable",
                        entries: unreadable, listed: issues.unreadableListed,
                        total: issues.unreadable, truncated: issues.unreadableTruncated,
                        empty: "No unreadable items. The result is complete.")

                    section(
                        title: "Skipped on purpose",
                        summary: "\(issues.symlinks) symlinks, \(issues.otherFilesystems) other filesystems, \(issues.specialFiles) special files",
                        entries: skipped, listed: issues.skippedListed,
                        total: issues.skipped, truncated: issues.skippedTruncated,
                        empty: "Nothing was skipped.")

                    Text("Tiny or zero-byte files that scanned fine are not issues. They appear in the list, not here.")
                        .font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
                }
                .padding(Space.s05)
            }
        }
        .frame(minWidth: 620, idealWidth: 700, minHeight: 440, idealHeight: 560)
        .background(Color(Carbon.background))
    }

    @ViewBuilder
    private func section(title: String, summary: String, entries: [IssueEntry], listed: UInt64,
                         total: UInt64, truncated: Bool, empty: String) -> some View {
        VStack(alignment: .leading, spacing: Space.s03) {
            Text(title).font(.system(size: 14, weight: .semibold)).foregroundStyle(Color(Carbon.textPrimary))
            Text(summary).font(.system(size: 12)).foregroundStyle(Color(Carbon.textSecondary))
            if total == 0 {
                Text(empty).font(.system(size: 14)).foregroundStyle(Color(Carbon.textSecondary))
            } else {
                if truncated {
                    Label("Only a capped set of paths was kept: showing \(listed) of \(total). The counts above are exact.",
                          systemImage: "info.circle")
                        .font(.system(size: 12)).foregroundStyle(Color(Carbon.supportWarning))
                }
                VStack(spacing: 0) {
                    ForEach(entries) { entry in
                        VStack(alignment: .leading, spacing: Space.s01) {
                            Text(entry.displayPath).font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(Color(Carbon.textPrimary)).textSelection(.enabled)
                                .fixedSize(horizontal: false, vertical: true)
                            Text("\(label(entry.kind)): \(entry.reason)").font(.system(size: 12))
                                .foregroundStyle(Color(Carbon.textSecondary))
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, Space.s04).padding(.vertical, Space.s03)
                        Divider()
                    }
                }
                .background(Color(Carbon.layer))
            }
        }
    }

    private func label(_ kind: IssueKind) -> String {
        switch kind {
        case .unreadable: return "Unreadable"
        case .symlink: return "Symlink"
        case .otherFilesystem: return "Other filesystem"
        case .specialFile: return "Special file"
        }
    }
}
