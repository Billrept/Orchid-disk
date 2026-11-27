// Carbon Design System guidance applied to AppKit/SwiftUI.
//
// Source: IBM Carbon MCP (docs_search), consulted at design time only.
//  * Spacing: 8 px mini unit; scale 2, 4, 8, 12, 16, 24, 32, 40, 48 px
//    ($spacing-01 ... $spacing-09).
//  * Type: IBM Plex Sans in Carbon's productive set; body-compact-01 14 px,
//    label-01 12 px, heading-03 20 px. Plex is not bundled or installed, so
//    the system font is used at Carbon's sizes.
//  * Theme: follow the system appearance, as Carbon's "system preferences"
//    guidance says: Gray 10 in light, Gray 100 in dark.
//  * Tokens used: $background, $layer-01, $layer-hover, $layer-selected,
//    $text-primary, $text-secondary, $border-subtle, $focus (Blue 60 #0f62fe
//    in light; white in dark), $support-error, $support-warning.
//  * Menus: context menus open on right-click, stay above content until an
//    item is chosen or the menu is dismissed, and hold at most 12 items.
//    This app's menu has 5.
//  * Accessibility: focus is shown with a 2 px $focus outline; selection is
//    never color-only (outline plus bold name); disabled items are dimmed and
//    stay in the menu so the order is stable.
// The categorical series colors below are Carbon's data-visualization
// categorical palette. The MCP returned the section text but not the hex
// list, so these values come from the Carbon Charts palette as published.
// Verify them against the Carbon site before treating them as authoritative.

import AppKit
import SwiftUI

enum Space {
    static let s01: CGFloat = 2, s02: CGFloat = 4, s03: CGFloat = 8, s04: CGFloat = 12
    static let s05: CGFloat = 16, s06: CGFloat = 24, s07: CGFloat = 32
    static let rowHeight: CGFloat = 32
}

enum TypeStyle {
    static let bodyCompact01 = NSFont.systemFont(ofSize: 14)
    static let bodyCompact01Strong = NSFont.systemFont(ofSize: 14, weight: .semibold)
    static let label01 = NSFont.systemFont(ofSize: 12)
    static let heading03 = NSFont.systemFont(ofSize: 20, weight: .semibold)
}

private func hex(_ value: UInt32) -> NSColor {
    NSColor(srgbRed: CGFloat((value >> 16) & 0xff) / 255, green: CGFloat((value >> 8) & 0xff) / 255,
            blue: CGFloat(value & 0xff) / 255, alpha: 1)
}

private func themed(light: UInt32, dark: UInt32) -> NSColor {
    NSColor(name: nil) { appearance in
        appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? hex(dark) : hex(light)
    }
}

enum Carbon {
    static let background = themed(light: 0xf4f4f4, dark: 0x161616)
    static let layer = themed(light: 0xffffff, dark: 0x262626)
    static let layerHover = themed(light: 0xe8e8e8, dark: 0x333333)
    static let layerSelected = themed(light: 0xe0e0e0, dark: 0x393939)
    static let textPrimary = themed(light: 0x161616, dark: 0xf4f4f4)
    static let textSecondary = themed(light: 0x525252, dark: 0xc6c6c6)
    static let textDisabled = themed(light: 0x8d8d8d, dark: 0x6f6f6f)
    static let borderSubtle = themed(light: 0xc6c6c6, dark: 0x393939)
    static let focus = themed(light: 0x0f62fe, dark: 0xffffff)
    static let interactive = themed(light: 0x0f62fe, dark: 0x4589ff)
    static let supportError = themed(light: 0xda1e28, dark: 0xfa4d56)
    static let supportWarning = themed(light: 0xb28600, dark: 0xf1c21b)

    /// Carbon categorical data-visualization sequence, applied in order.
    static let categorical: [NSColor] = [
        0x6929c4, 0x1192e8, 0x005d5d, 0x9f1853, 0xfa4d56, 0x520408, 0x198038,
        0x002d9c, 0xee538b, 0xb28600, 0x009d9a, 0x012749, 0x8a3800, 0xa56eff,
    ].map(hex)

    static func series(_ branch: Int?) -> NSColor {
        guard let branch else { return layer }
        return categorical[branch % categorical.count]
    }
}

extension Color {
    init(_ ns: NSColor) { self.init(nsColor: ns) }
}

/// Resolves a dynamic color for the view's current appearance.
func resolved(_ color: NSColor, in view: NSView) -> CGColor {
    var cg = color.cgColor
    view.effectiveAppearance.performAsCurrentDrawingAppearance { cg = color.cgColor }
    return cg
}
