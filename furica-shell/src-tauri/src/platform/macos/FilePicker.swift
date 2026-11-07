import AppKit
import Foundation

// Tauri dispatches this synchronous FFI call onto the application main thread.
@_cdecl("furica_select_path")
func furicaSelectPath(_ directory: Bool, _ current: UnsafePointer<CChar>,
                      _ title: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let panel = NSOpenPanel()
    panel.title = String(cString: title)
    panel.prompt = "选择"
    panel.canChooseFiles = !directory
    panel.canChooseDirectories = directory
    panel.allowsMultipleSelection = false
    panel.canCreateDirectories = directory
    panel.treatsFilePackagesAsDirectories = true

    let path = String(cString: current)
    if !path.isEmpty, (path as NSString).isAbsolutePath {
        var url = URL(fileURLWithPath: path)
        var isDirectory: ObjCBool = false
        if FileManager.default.fileExists(atPath: path, isDirectory: &isDirectory),
           !isDirectory.boolValue {
            panel.nameFieldStringValue = url.lastPathComponent
            url.deleteLastPathComponent()
        }
        // A moved or missing file should still open near its previous location.
        while !FileManager.default.fileExists(atPath: url.path), url.path != "/" {
            url.deleteLastPathComponent()
        }
        panel.directoryURL = url
    }

    guard panel.runModal() == .OK, let url = panel.url else { return nil }
    return strdup(url.path)
}

@_cdecl("furica_release_path")
func furicaReleasePath(_ path: UnsafeMutablePointer<CChar>) {
    free(path)
}
