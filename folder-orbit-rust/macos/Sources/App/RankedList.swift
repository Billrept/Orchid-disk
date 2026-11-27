// The ranked list: an NSTableView so focus, arrow keys, accessibility and
// native context menus behave like any Mac list. Rows come straight from the
// Rust engine, in its order, including empty folders and zero-byte files.

import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// Native Finder icons, cached by file type so scrolling a long list does not
/// ask the system again for every row.
@MainActor
enum FileIcons {
    private static var cache: [String: NSImage] = [:]

    static func icon(name: String, isDirectory: Bool) -> NSImage {
        let ext = isDirectory ? "" : (name as NSString).pathExtension.lowercased()
        let key = isDirectory ? "<dir>" : ext
        if let hit = cache[key] { return hit }
        let type: UTType = isDirectory ? .folder : (UTType(filenameExtension: ext) ?? .data)
        let image = NSWorkspace.shared.icon(for: type)
        image.size = NSSize(width: 16, height: 16)
        cache[key] = image
        return image
    }
}

final class RankedTable: NSTableView {
    weak var model: AppModel?

    override var acceptsFirstResponder: Bool { true }

    override func keyDown(with event: NSEvent) {
        if !KeyRouter.handle(event, model: model) { super.keyDown(with: event) }
    }

    /// The menu is built for the row under the pointer, not the selected row.
    override func menu(for event: NSEvent) -> NSMenu? {
        guard let model else { return nil }
        let row = self.row(at: convert(event.locationInWindow, from: nil))
        guard let path = model.engine.rowPath(row) else { return nil }
        return ContextMenuBuilder.menu(for: path, model: model)
    }
}

final class RankedCell: NSTableCellView {
    let icon = NSImageView()
    let name = NSTextField(labelWithString: "")
    let size = NSTextField(labelWithString: "")
    /// Small marker in the chart's colour for this row's branch.
    let marker = NSView()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        marker.wantsLayer = true
        marker.layer?.cornerRadius = 4
        name.font = TypeStyle.bodyCompact01
        name.lineBreakMode = .byTruncatingMiddle
        size.font = TypeStyle.label01
        size.textColor = Carbon.textSecondary
        size.alignment = .right
        icon.imageScaling = .scaleProportionallyDown
        for v in [marker, icon, name, size] { addSubview(v) }
        textField = name
        imageView = icon
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The labels inside a row are not interactive. Taking their hits here
    /// means a right-click anywhere on the row reaches the table's menu, which
    /// is built for the row under the pointer.
    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        var view: NSView? = superview
        while let current = view, !(current is RankedTable) { view = current.superview }
        return (view as? RankedTable)?.menu(for: event)
    }

    var markerColor: NSColor = Carbon.categorical[0] { didSet { needsLayout = true } }

    override func layout() {
        super.layout()
        let h = bounds.height
        marker.frame = NSRect(x: Space.s04, y: (h - 8) / 2, width: 8, height: 8)
        marker.layer?.backgroundColor = resolved(markerColor, in: self)
        icon.frame = NSRect(x: marker.frame.maxX + Space.s03, y: (h - 16) / 2, width: 16, height: 16)
        let sizeW: CGFloat = 76
        size.frame = NSRect(x: bounds.width - sizeW - Space.s04, y: (h - 16) / 2, width: sizeW, height: 16)
        name.frame = NSRect(x: icon.frame.maxX + Space.s03, y: (h - 18) / 2,
                            width: max(0, size.frame.minX - icon.frame.maxX - Space.s05), height: 18)
    }
}

struct RankedListRepresentable: NSViewRepresentable {
    @ObservedObject var model: AppModel

    func makeCoordinator() -> Coordinator { Coordinator(model) }

    func makeNSView(context: Context) -> NSScrollView {
        let table = RankedTable()
        table.model = model
        table.headerView = nil
        table.rowHeight = 28
        table.intercellSpacing = NSSize(width: 0, height: 0)
        table.style = .plain
        table.allowsEmptySelection = true
        table.allowsMultipleSelection = false
        table.backgroundColor = Carbon.layer
        table.usesAlternatingRowBackgroundColors = false
        table.focusRingType = .exterior
        table.setAccessibilityLabel("Items in the current folder, largest first")
        let column = NSTableColumn(identifier: .init("item"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.dataSource = context.coordinator
        table.delegate = context.coordinator
        table.target = context.coordinator
        table.doubleAction = #selector(Coordinator.doubleClicked(_:))
        context.coordinator.table = table

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.model = model
        context.coordinator.reload(revision: model.revision)
    }

    @MainActor
    final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        var model: AppModel
        weak var table: RankedTable?
        private var built = -1
        private var applying = false
        private var focusedResult: UInt64 = 0

        init(_ model: AppModel) { self.model = model }

        func reload(revision: Int) {
            guard revision != built, let table else { return }
            built = revision
            applying = true
            table.reloadData()
            // The keyboard cursor and the selected item are separate in the engine;
            // the table highlights the cursor row and the cell marks the selected one.
            if let cursor = model.chart.cursor, cursor < table.numberOfRows {
                table.selectRowIndexes([cursor], byExtendingSelection: false)
                table.scrollRowToVisible(cursor)
            } else {
                table.deselectAll(nil)
            }
            applying = false
            // A new result takes keyboard focus so arrows and Space work at once.
            if model.resultID != 0, model.resultID != focusedResult {
                focusedResult = model.resultID
                table.window?.makeFirstResponder(table)
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int { model.chart.available ? model.chart.rankedCount : 0 }

        func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
            guard let info = model.engine.row(row) else { return nil }
            let id = NSUserInterfaceItemIdentifier("cell")
            let cell = (tableView.makeView(withIdentifier: id, owner: nil) as? RankedCell) ?? {
                let c = RankedCell(frame: .zero); c.identifier = id; return c
            }()
            cell.name.stringValue = info.name + (info.incomplete ? "  (incomplete)" : "")
            cell.name.font = info.selected ? TypeStyle.bodyCompact01Strong : TypeStyle.bodyCompact01
            cell.name.textColor = Carbon.textPrimary
            cell.size.stringValue = Engine.formatBytes(info.size)
            cell.icon.image = FileIcons.icon(name: info.name, isDirectory: info.isDirectory)
            // Same colour the chart gives this item's branch (the row index).
            cell.markerColor = Carbon.series(row)
            cell.setAccessibilityLabel("\(info.name), \(info.isDirectory ? "folder" : "file"), \(Engine.formatBytes(info.size))"
                + (info.selected ? ", selected" : "") + (info.incomplete ? ", incomplete" : ""))
            return cell
        }

        func tableViewSelectionDidChange(_ notification: Notification) {
            guard !applying, let table else { return }
            let row = table.selectedRow
            guard let path = model.engine.rowPath(row), let ref = model.ref(path) else { return }
            // A click or arrow in the table selects that row in the engine,
            // which also moves the keyboard cursor to it.
            model.select(ref)
        }

        @objc func doubleClicked(_ sender: NSTableView) {
            let row = sender.clickedRow
            guard let path = model.engine.rowPath(row) else { return }
            model.drill(to: path)
        }
    }
}
