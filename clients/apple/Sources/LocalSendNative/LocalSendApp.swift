import Foundation
import SwiftUI
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

// MARK: - Direct bindings to the shared Rust C ABI (no modulemap required)

@_silgen_name("ls_start")
private func c_ls_start(_ configDir: UnsafePointer<CChar>?, _ alias: UnsafePointer<CChar>?,
                        _ port: UInt16, _ destination: UnsafePointer<CChar>?, _ kind: UInt8)
    -> UnsafeMutableRawPointer?

@_silgen_name("ls_stop")
private func c_ls_stop(_ handle: UnsafeMutableRawPointer?)

@_silgen_name("ls_poll_events")
private func c_ls_poll_events(_ handle: UnsafeMutableRawPointer?, _ max: Int32)
    -> UnsafeMutablePointer<CChar>?

@_silgen_name("ls_status")
private func c_ls_status(_ handle: UnsafeMutableRawPointer?) -> UnsafeMutablePointer<CChar>?

@_silgen_name("ls_send_files")
private func c_ls_send_files(_ handle: UnsafeMutableRawPointer?,
                             _ fingerprint: UnsafePointer<CChar>?,
                             _ pathsJson: UnsafePointer<CChar>?) -> Int32

@_silgen_name("ls_send_text")
private func c_ls_send_text(_ handle: UnsafeMutableRawPointer?,
                            _ fingerprint: UnsafePointer<CChar>?,
                            _ text: UnsafePointer<CChar>?) -> Int32

@_silgen_name("ls_decide_receive")
private func c_ls_decide_receive(_ handle: UnsafeMutableRawPointer?,
                                 _ sessionId: UnsafePointer<CChar>?,
                                 _ decision: UInt8) -> Int32

@_silgen_name("ls_pair_device")
private func c_ls_pair_device(_ handle: UnsafeMutableRawPointer?,
                              _ fingerprint: UnsafePointer<CChar>?) -> Int32

@_silgen_name("ls_last_error")
private func c_ls_last_error() -> UnsafeMutablePointer<CChar>?

@_silgen_name("ls_free_string")
private func c_ls_free_string(_ ptr: UnsafeMutablePointer<CChar>?)

private func takeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
    guard let ptr else { return nil }
    defer { c_ls_free_string(ptr) }
    return String(cString: ptr)
}

// MARK: - Models

struct DeviceItem: Identifiable, Hashable {
    let fingerprint: String
    let alias: String
    let host: String
    let port: Int
    let deviceType: String
    let paired: Bool
    var id: String { fingerprint }

    static func parse(_ obj: [String: Any]) -> DeviceItem? {
        guard let fp = obj["fingerprint"] as? String, !fp.isEmpty else { return nil }
        return DeviceItem(
            fingerprint: fp,
            alias: obj["alias"] as? String ?? "未知设备",
            host: obj["host"] as? String ?? "",
            port: obj["port"] as? Int ?? 53317,
            deviceType: obj["device_type"] as? String ?? "Desktop",
            paired: obj["paired"] as? Bool ?? false
        )
    }
}

struct ReceiveRequest: Identifiable {
    let sessionId: String
    let alias: String
    let fingerprint: String
    let total: Int64
    let files: [String]
    var id: String { sessionId }
}

struct ProgressState {
    var active = false
    var direction = ""
    var alias = ""
    var bytes: Int64 = 0
    var total: Int64 = 0
}

struct LogLine: Identifiable {
    let id = UUID()
    let time: String
    let level: String
    let text: String
}

func formatBytes(_ bytes: Int64) -> String {
    var v = Double(bytes)
    let units = ["B", "KB", "MB", "GB"]
    var i = 0
    while v >= 1000 && i < units.count - 1 { v /= 1000; i += 1 }
    return i == 0 ? "\(bytes) B" : String(format: "%.1f %@", v, units[i])
}

// MARK: - Runtime store

@MainActor
final class RuntimeStore: ObservableObject {
    @Published var devices: [DeviceItem] = []
    @Published var selected: DeviceItem?
    @Published var request: ReceiveRequest?
    @Published var progress = ProgressState()
    @Published var logs: [LogLine] = []
    @Published var statusText = "正在启动…"
    @Published var alias: String = {
        #if canImport(AppKit)
        return Host.current().localizedName ?? "LocalSend"
        #else
        return UIDevice.current.name
        #endif
    }()
    @Published var destination = ""
    @Published var messageText = ""
    @Published var fileImporterPresented = false

    private var handle: UnsafeMutableRawPointer?
    private var timer: Timer?

    init() {
        let configDir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first?.appendingPathComponent("LocalSendNative", isDirectory: true)
        let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        try? FileManager.default.createDirectory(at: configDir!, withIntermediateDirectories: true)

        let cfg = configDir?.path.withCString { strdup($0) }
        let dst = downloads?.path.withCString { strdup($0) }
        let aliasCopy = alias.withCString { strdup($0) }
        defer { free(cfg); free(dst); free(aliasCopy) }

        handle = c_ls_start(cfg, aliasCopy, 53317, dst, 0)
        if handle != nil {
            destination = downloads?.path ?? ""
            appendLog("Rust 核心已启动", "info")
            timer = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] _ in
                Task { @MainActor in self?.poll() }
            }
        } else {
            statusText = "启动失败"
            appendLog(takeCString(c_ls_last_error()) ?? "无法启动 Rust 核心", "error")
        }
    }

    deinit {
        timer?.invalidate()
        if let handle { c_ls_stop(handle) }
    }

    func appendLog(_ text: String, _ level: String = "info") {
        let fmt = DateFormatter()
        fmt.dateFormat = "HH:mm:ss"
        logs.append(LogLine(time: fmt.string(from: Date()), level: level, text: text))
        if logs.count > 300 { logs.removeFirst(logs.count - 300) }
    }

    private func poll() {
        guard let handle else { return }
        guard let raw = c_ls_poll_events(handle, 64),
              let json = takeCString(raw),
              let data = json.data(using: .utf8),
              let events = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]]
        else { return }
        for ev in events {
            let type = ev["type"] as? String ?? ""
            switch type {
            case "ready":
                statusText = "运行中 · \(ev["alias"] as? String ?? "") · 端口 \(ev["port"] as? Int ?? 53317)"
            case "devices":
                if let arr = ev["devices"] as? [[String: Any]] {
                    devices = arr.compactMap(DeviceItem.parse)
                    statusText = "运行中 · 发现 \(devices.count) 台设备"
                    if let sel = selected, !devices.contains(where: { $0.fingerprint == sel.fingerprint }) {
                        selected = nil
                    }
                }
            case "receive_request":
                let files = (ev["files"] as? [[String: Any]])?.compactMap { $0["name"] as? String } ?? []
                request = ReceiveRequest(
                    sessionId: ev["session_id"] as? String ?? "",
                    alias: ev["alias"] as? String ?? "未知设备",
                    fingerprint: ev["fingerprint"] as? String ?? "",
                    total: Int64(ev["total"] as? Int ?? 0),
                    files: files
                )
            case "request_aborted":
                request = nil
                appendLog("对方取消了发送请求", "warn")
            case "progress":
                progress.active = true
                progress.direction = ev["direction"] as? String ?? ""
                progress.alias = ev["alias"] as? String ?? ""
                progress.bytes = Int64(ev["bytes"] as? Int ?? 0)
                progress.total = Int64(ev["total"] as? Int ?? 0)
            case "transfer_done":
                progress.active = false
                let ok = ev["success"] as? Bool ?? false
                appendLog("\(ev["direction"] as? String ?? "") 完成：\(ok ? "成功" : "失败") · \(ev["message"] as? String ?? "")", ok ? "info" : "warn")
            case "message":
                appendLog("来自 \(ev["alias"] as? String ?? "") 的消息：\(ev["text"] as? String ?? "")")
            case "log", "error":
                appendLog(ev["message"] as? String ?? "", ev["level"] as? String ?? "info")
            default:
                break
            }
        }
    }

    private func lastError() -> String {
        takeCString(c_ls_last_error()) ?? "未知错误"
    }

    func decide(_ value: UInt8) {
        guard let handle, let req = request else { return }
        let rc = req.sessionId.withCString { sid in
            c_ls_decide_receive(handle, sid, value)
        }
        if rc != 0 { appendLog("应答失败：" + lastError(), "error") }
        request = nil
    }

    func pairSelected() {
        guard let handle, let device = selected else { return }
        let rc = device.fingerprint.withCString { c_ls_pair_device(handle, $0) }
        if rc != 0 { appendLog("配对失败：" + lastError(), "error") }
        else { appendLog("已配对 \(device.alias)（后续自动接收）") }
    }

    func sendText() {
        guard let handle, let device = selected else {
            appendLog("请先选择一台设备", "warn")
            return
        }
        let text = messageText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        let rc = device.fingerprint.withCString { fp in
            text.withCString { c_ls_send_text(handle, fp, $0) }
        }
        if rc != 0 { appendLog("发送文本失败：" + lastError(), "error") }
        else { appendLog("已向 \(device.alias) 发送文本"); messageText = "" }
    }

    func sendFiles(_ urls: [URL]) {
        guard let handle, let device = selected else {
            appendLog("请先选择一台设备", "warn")
            return
        }
        let paths = urls.compactMap { $0.path }
        guard let data = try? JSONSerialization.data(withJSONObject: paths),
              let json = String(data: data, encoding: .utf8) else { return }
        let rc = device.fingerprint.withCString { fp in
            json.withCString { c_ls_send_files(handle, fp, $0) }
        }
        if rc != 0 { appendLog("发送失败：" + lastError(), "error") }
        else { appendLog("开始向 \(device.alias) 发送 \(paths.count) 个文件") }
    }

    #if canImport(AppKit)
    func pickFiles() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        guard panel.runModal() == .OK else { return }
        sendFiles(panel.urls)
    }
    #endif

    func saveSettings() {
        let trimmed = alias.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first?.appendingPathComponent("LocalSendNative", isDirectory: true)
        try? trimmed.write(to: dir!.appendingPathComponent("alias.txt"), atomically: true, encoding: .utf8)
        appendLog("设置已保存（重启后生效）")
    }
}

// MARK: - SwiftUI views

struct ContentView: View {
    @StateObject private var store = RuntimeStore()

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading) {
                    Text("LocalSend 原生版").font(.title2).bold()
                    Text(store.statusText).font(.caption).foregroundColor(.secondary)
                }
                Spacer()
                Button("配对选中设备") { store.pairSelected() }
            }

            if let req = store.request {
                VStack(alignment: .leading, spacing: 6) {
                    Text("来自 \(req.alias) 的发送请求（\(req.files.count) 个文件，\(formatBytes(req.total))）")
                        .font(.subheadline).bold()
                    Text(req.files.prefix(5).joined(separator: "、"))
                        .font(.caption).foregroundColor(.secondary).lineLimit(1)
                    HStack {
                        Button("拒绝") { store.decide(2) }
                        Button("接受") { store.decide(1) }.buttonStyle(.borderedProminent)
                        Button("接受并配对") { store.decide(3) }
                    }
                }
                .padding()
                .background(Color.orange.opacity(0.14))
                .cornerRadius(8)
            }

            if store.progress.active {
                VStack(alignment: .leading, spacing: 4) {
                    Text("\(store.progress.direction == "send" ? "发送" : "接收") · \(store.progress.alias) · \(formatBytes(store.progress.bytes)) / \(formatBytes(store.progress.total))")
                        .font(.caption)
                    ProgressView(value: Double(store.progress.bytes),
                                 total: max(1, Double(store.progress.total)))
                }
            }

            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading) {
                    Text("附近设备").font(.headline)
                    List(store.devices, selection: $store.selected) { device in
                        HStack {
                            VStack(alignment: .leading) {
                                Text(device.alias + (device.paired ? " ★" : ""))
                                Text("\(device.host):\(device.port) · \(device.deviceType)")
                                    .font(.caption).foregroundColor(.secondary)
                            }
                        }
                    }
                }
                .frame(minWidth: 260)

                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("发送给选中设备").font(.headline)
                        Text(store.selected?.alias ?? "（未选择设备）")
                            .font(.caption).foregroundColor(.secondary)
                        #if canImport(AppKit)
                        Button("选择文件并发送") { store.pickFiles() }
                        #else
                        Button("选择文件并发送") { store.fileImporterPresented = true }
                        #endif
                        Text("或发送文本消息").font(.caption)
                        TextEditor(text: $store.messageText)
                            .frame(height: 70)
                            .border(Color.gray.opacity(0.3))
                        Button("发送文本") { store.sendText() }

                        Divider()
                        Text("本机设置").font(.headline)
                        Text("设备名称（重启生效）").font(.caption)
                        TextField("设备名称", text: $store.alias)
                            .textFieldStyle(.roundedBorder)
                        Text("接收目录").font(.caption).foregroundColor(.secondary)
                        Text(store.destination).font(.caption2).foregroundColor(.secondary)
                        Button("保存设置") { store.saveSettings() }
                    }
                    .padding()
                }
                .frame(minWidth: 280)
            }
            .frame(minHeight: 280)

            VStack(alignment: .leading) {
                Text("日志").font(.caption).bold()
                ScrollView {
                    ForEach(store.logs.suffix(80)) { line in
                        Text("[\(line.time)] [\(line.level)] \(line.text)")
                            .font(.system(size: 11, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .frame(height: 100)
            }
        }
        .padding(16)
        #if canImport(UIKit)
        .fileImporter(isPresented: $store.fileImporterPresented,
                      allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result {
                let accessed = urls.map { url -> URL in
                    if url.startAccessingSecurityScopedResource() { return url }
                    return url
                }
                store.sendFiles(accessed)
                accessed.forEach { $0.stopAccessingSecurityScopedResource() }
            }
        }
        #endif
    }
}

@main
struct LocalSendApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }
}
