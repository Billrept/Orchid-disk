// Native context menus and keyboard routing.
//
// The menu is a real NSMenu shown by AppKit, so it stays open until an item
// is chosen or it is dismissed (unlike the egui preview's one-frame popup).
// It is built for the item under the pointer at the moment of the click, and
// each menu item carries the ItemRef (index path + result ID) it was built
// for. When an item is chosen, AppModel.perform re-checks that the result is
// still the current one and that the item still exists before acting.

import AppKit

/// Carried by each menu item: what it acts on and which result that belongs to.
final class MenuPayload: NSObject {
    let action: ItemAction
    let ref: ItemRef
    init(_ action: ItemAction, _ ref: ItemRef) {
        self.action = action
        self.ref = ref
    }
}

@MainActor
final class MenuActionTarget: NSObject {
    static let shared = MenuActionTarget()
    weak var model: AppModel?

    @objc func choose(_ sender: NSMenuItem) {
        guard let payload = sender.representedObject as? MenuPayload else { return }
        model?.perform(payload.action, on: payload.ref)
    }
}

@MainActor
enum ContextMenuBuilder {
    /// Builds the menu for the item at `path`, or nil when the engine
    /// refuses it (no current result, or a path that no longer resolves).
    static func menu(for path: ItemPath, model: AppModel) -> NSMenu? {
        guard let ref = model.ref(path),
              case .success(let actions) = model.engine.actions(for: ref.path, resultID: ref.resultID)
        else { return nil }
        // Pointing at an item makes it the selected one, so the menu, the
        // highlight and the list all agree about what is being acted on.
        if model.engine.selectedPath() != ref.path { model.select(ref) }

        let menu = NSMenu(title: "Item")
        menu.autoenablesItems = false
        MenuActionTarget.shared.model = model
        for action in actions {
            let item = NSMenuItem(title: Engine.label(action), action: #selector(MenuActionTarget.choose(_:)),
                                  keyEquivalent: action == .preview ? " " : "")
            if action == .preview { item.keyEquivalentModifierMask = [] }
            item.target = MenuActionTarget.shared
            item.representedObject = MenuPayload(action, ref)
            item.isEnabled = Engine.isEnabled(action)
            menu.addItem(item)
            if action == .preview || action == .openInTerminal { /* groups stay flat: 5 items */ }
        }
        return menu
    }
}

/// Keyboard handling shared by the list and the chart. Returns true when the
/// key was handled.
@MainActor
enum KeyRouter {
    static func handle(_ event: NSEvent, model: AppModel?) -> Bool {
        guard let model, model.chart.available else { return false }
        let mods = event.modifierFlags.intersection([.command, .control, .option])
        guard mods.isEmpty else { return false }
        switch event.keyCode {
        case 126: model.navigate(.up)            // up arrow
        case 125: model.navigate(.down)          // down arrow
        case 124, 36, 76: model.navigate(.drillIn) // right arrow, return, enter
        case 123, 53: model.navigate(.drillOut)  // left arrow, escape
        case 49: model.togglePreview()           // space
        default: return false
        }
        return true
    }
}
