using System.Collections.ObjectModel;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Threading;
using Microsoft.Win32;

namespace LocalSend.Native;

public partial class MainWindow : Window
{
    private readonly ObservableCollection<DeviceItem> _devices = new();
    private IntPtr _handle;
    private readonly DispatcherTimer _timer;
    private ReceiveRequest? _request;
    private string _configDir = "";
    private string _destination = "";

    public MainWindow()
    {
        InitializeComponent();
        DeviceList.ItemsSource = _devices;

        _configDir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
            "LocalSendNative");
        _destination = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
            "Downloads");
        AliasText.Text = Environment.MachineName;
        DestinationText.Text = _destination;

        _timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(200) };
        _timer.Tick += (_, _) => PollEvents();

        try
        {
            _handle = Ffi.ls_start(_configDir, Environment.MachineName, 53317, _destination, 0);
            if (_handle == IntPtr.Zero)
            {
                AppendLog("启动失败：" + Ffi.LastError(), "error");
                StatusText.Text = "启动失败";
                return;
            }
            StatusText.Text = "运行中 · 正在发现附近设备…";
            AppendLog("Rust 核心已启动，配置目录：" + _configDir);
            _timer.Start();
        }
        catch (Exception ex)
        {
            AppendLog("无法加载 localsend_ffi.dll：" + ex.Message, "error");
            StatusText.Text = "启动失败";
        }
    }

    private DeviceItem? Selected => DeviceList.SelectedItem as DeviceItem;

    private void DeviceList_SelectionChanged(object sender, System.Windows.Controls.SelectionChangedEventArgs e)
    {
        SelectedDeviceText.Text = Selected is { } d ? $"{d.Display} · {d.Detail}" : "（未选择设备）";
    }

    private void AppendLog(string text, string level = "info")
    {
        if (LogText.Text.Length > 20000)
            LogText.Clear();
        LogText.AppendText($"[{DateTime.Now:HH:mm:ss}] [{level}] {text}\n");
        LogText.ScrollToEnd();
    }

    private void PollEvents()
    {
        if (_handle == IntPtr.Zero) return;
        using var doc = Ffi.PollEvents(_handle, 64);
        if (doc is null) return;
        foreach (var ev in doc.RootElement.EnumerateArray())
        {
            var type = ev.GetProperty("type").GetString() ?? "";
            switch (type)
            {
                case "ready":
                    StatusText.Text = $"运行中 · {ev.GetProperty("alias").GetString()} · 端口 {ev.GetProperty("port")}";
                    break;
                case "devices":
                    UpdateDevices(ev.GetProperty("devices"));
                    break;
                case "receive_request":
                    ShowRequest(ev);
                    break;
                case "request_aborted":
                    HideRequest();
                    AppendLog("对方取消了发送请求");
                    break;
                case "progress":
                    ShowProgress(ev);
                    break;
                case "transfer_done":
                    ProgressPanel.Visibility = Visibility.Collapsed;
                    var ok = ev.TryGetProperty("success", out var s) && s.ValueKind == JsonValueKind.True;
                    AppendLog($"{ev.GetProperty("direction")} 完成：{(ok ? "成功" : "失败")} · {ev.GetProperty("message").GetString() ?? ""}",
                        ok ? "info" : "warn");
                    break;
                case "message":
                    MessageBox.Show(ev.GetProperty("text").GetString() ?? "",
                        $"来自 {ev.GetProperty("alias").GetString()} 的消息");
                    break;
                case "log":
                case "error":
                    AppendLog(ev.TryGetProperty("message", out var m) ? m.GetString() ?? "" : "",
                        ev.TryGetProperty("level", out var l) ? l.GetString() ?? "info" : "info");
                    break;
            }
        }
    }

    private void UpdateDevices(JsonElement array)
    {
        var list = array.EnumerateArray()
            .Select(DeviceItem.FromJson)
            .Where(d => d is not null)
            .Cast<DeviceItem>()
            .ToList();
        _devices.Clear();
        foreach (var d in list) _devices.Add(d);
        StatusText.Text = $"运行中 · 发现 {list.Count} 台设备";
    }

    private void ShowRequest(JsonElement ev)
    {
        var files = new List<string>();
        if (ev.TryGetProperty("files", out var arr))
            foreach (var f in arr.EnumerateArray())
                files.Add(f.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "");
        _request = new ReceiveRequest(
            ev.GetProperty("session_id").GetString() ?? "",
            ev.GetProperty("alias").GetString() ?? "未知设备",
            ev.GetProperty("fingerprint").GetString() ?? "",
            ev.TryGetProperty("total", out var t) ? t.GetInt64() : 0,
            files);
        RequestTitle.Text = $"来自 {_request.Alias} 的发送请求（{files.Count} 个文件，{FormatBytes(_request.Total)}）";
        RequestFiles.Text = string.Join("、", files.Take(5)) + (files.Count > 5 ? " …" : "");
        RequestBanner.Visibility = Visibility.Visible;
    }

    private void HideRequest()
    {
        _request = null;
        RequestBanner.Visibility = Visibility.Collapsed;
    }

    private void ShowProgress(JsonElement ev)
    {
        var bytes = ev.TryGetProperty("bytes", out var b) ? b.GetDouble() : 0;
        var total = ev.TryGetProperty("total", out var t) ? t.GetDouble() : 0;
        ProgressBar.Value = total > 0 ? Math.Min(100, bytes * 100.0 / total) : 0;
        var dir = ev.GetProperty("direction").GetString();
        var alias = ev.GetProperty("alias").GetString();
        ProgressLabel.Text = $"{(dir == "send" ? "发送" : "接收")} · {alias} · {FormatBytes((long)bytes)} / {FormatBytes((long)total)}";
        ProgressPanel.Visibility = Visibility.Visible;
    }

    private static string FormatBytes(long bytes)
    {
        double v = bytes;
        string[] units = { "B", "KB", "MB", "GB" };
        int i = 0;
        while (v >= 1000 && i < units.Length - 1) { v /= 1000; i++; }
        return i == 0 ? $"{bytes} B" : $"{v:.1f} {units[i]}";
    }

    private void Answer(byte decision)
    {
        if (_request is null || _handle == IntPtr.Zero) return;
        var rc = Ffi.ls_decide_receive(_handle, _request.SessionId, decision);
        if (rc != 0) AppendLog("应答失败：" + Ffi.LastError(), "error");
        HideRequest();
    }

    private void Accept_Click(object sender, RoutedEventArgs e) => Answer(1);
    private void Decline_Click(object sender, RoutedEventArgs e) => Answer(2);
    private void AcceptPair_Click(object sender, RoutedEventArgs e) => Answer(3);

    private void SendFiles_Click(object sender, RoutedEventArgs e)
    {
        var device = Selected;
        if (device is null || _handle == IntPtr.Zero)
        {
            MessageBox.Show("请先在左侧选择一台设备");
            return;
        }
        var dialog = new OpenFileDialog { Multiselect = true, Title = "选择要发送的文件" };
        if (dialog.ShowDialog() != true) return;
        var json = JsonSerializer.Serialize(dialog.FileNames);
        var rc = Ffi.ls_send_files(_handle, device.Fingerprint, json);
        if (rc != 0) AppendLog("发送失败：" + Ffi.LastError(), "error");
        else AppendLog($"开始向 {device.Alias} 发送 {dialog.FileNames.Length} 个文件");
    }

    private void SendText_Click(object sender, RoutedEventArgs e)
    {
        var device = Selected;
        if (device is null || _handle == IntPtr.Zero)
        {
            MessageBox.Show("请先在左侧选择一台设备");
            return;
        }
        var text = MessageText.Text.Trim();
        if (string.IsNullOrEmpty(text)) return;
        var rc = Ffi.ls_send_text(_handle, device.Fingerprint, text);
        if (rc != 0) AppendLog("发送文本失败：" + Ffi.LastError(), "error");
        else { AppendLog($"已向 {device.Alias} 发送文本"); MessageText.Clear(); }
    }

    private void Pair_Click(object sender, RoutedEventArgs e)
    {
        var device = Selected;
        if (device is null || _handle == IntPtr.Zero) return;
        var rc = Ffi.ls_pair_device(_handle, device.Fingerprint);
        if (rc != 0) AppendLog("配对失败：" + Ffi.LastError(), "error");
        else AppendLog($"已配对 {device.Alias}（后续将自动接收其文件）");
    }

    private void Cancel_Click(object sender, RoutedEventArgs e)
    {
        if (_handle != IntPtr.Zero) Ffi.ls_cancel_send(_handle);
    }

    private void BrowseDestination_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new OpenFileDialog
        {
            Title = "在目标目录中选择任意文件以确定保存位置",
            CheckFileExists = true,
        };
        if (dialog.ShowDialog() == true && !string.IsNullOrEmpty(dialog.FileName))
            DestinationText.Text = Path.GetDirectoryName(dialog.FileName) ?? DestinationText.Text;
    }

    private void SaveSettings_Click(object sender, RoutedEventArgs e)
    {
        _destination = DestinationText.Text.Trim();
        if (_handle != IntPtr.Zero && !string.IsNullOrWhiteSpace(AliasText.Text))
        {
            // Alias takes effect on next start; store desired value in config dir.
            Directory.CreateDirectory(_configDir);
            File.WriteAllText(Path.Combine(_configDir, "alias.txt"), AliasText.Text.Trim());
        }
        AppendLog("设置已保存（重启后生效）");
    }

    protected override void OnClosing(System.ComponentModel.CancelEventArgs e)
    {
        _timer.Stop();
        if (_handle != IntPtr.Zero)
        {
            Ffi.ls_stop(_handle);
            _handle = IntPtr.Zero;
        }
        base.OnClosing(e);
    }
}
