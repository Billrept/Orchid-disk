// OrchidDisk (working name; SwiftUI front end over the Rust engine).
//
// The app never scans at launch: the engine starts nothing until the user
// presses Scan or confirms a folder in the open panel. No state is saved, so
// there is nothing to restore.

import AppKit
import SwiftUI

@MainActor
enum Shared {
    static let model: AppModel? = AppModel()
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        Shared.model?.start()
        #if ORCHID_UI_CHECKS
        // `--live-check <scan-root> <out-dir>` runs the in-process checks on the
        // real window and quits. It is never run by a normal launch.
        let args = CommandLine.arguments
        if let at = args.firstIndex(of: "--live-check"), args.count > at + 2, let model = Shared.model {
            LiveCheck.schedule(model: model, root: URL(fileURLWithPath: args[at + 1], isDirectory: true),
                               out: URL(fileURLWithPath: args[at + 2], isDirectory: true))
        }
        #endif
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    func applicationWillTerminate(_ notification: Notification) {
        MainActor.assumeIsolated { Shared.model?.cancel(); Shared.model?.stop() }
    }
}

@main
struct OrchidDiskApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        WindowGroup("OrchidDisk") {
            if let model = Shared.model {
                ContentView(model: model)
            } else {
                Text("The scan engine could not start.").padding(Space.s06)
            }
        }
        .windowResizability(.contentMinSize)
        .windowToolbarStyle(.unified(showsTitle: false))
        .defaultSize(width: 1040, height: 680)
        .commands {
            CommandGroup(replacing: .newItem) {}
        }
    }
}
