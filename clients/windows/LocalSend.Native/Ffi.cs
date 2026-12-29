using System.Runtime.InteropServices;
using System.Text.Json;

namespace LocalSend.Native;

/// <summary>P/Invoke bindings for the shared Rust FFI library.</summary>
internal static class Ffi
{
    private const string Lib = "localsend_ffi";

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr ls_start(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string configDir,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string? alias,
        ushort port,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string? destination,
        byte deviceKind);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern void ls_stop(IntPtr handle);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr ls_poll_events(IntPtr handle, int max);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr ls_status(IntPtr handle);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr ls_devices(IntPtr handle);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int ls_send_files(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string fingerprint,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string pathsJson);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int ls_send_text(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string fingerprint,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string text);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int ls_decide_receive(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string sessionId,
        byte decision);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int ls_cancel_send(IntPtr handle);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int ls_pair_device(
        IntPtr handle,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string fingerprint);

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr ls_last_error();

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern void ls_free_string(IntPtr ptr);

    public static string? TakeString(IntPtr ptr)
    {
        if (ptr == IntPtr.Zero) return null;
        try
        {
            return Marshal.PtrToStringUTF8(ptr);
        }
        finally
        {
            ls_free_string(ptr);
        }
    }

    public static string LastError() => TakeString(ls_last_error()) ?? "未知错误";

    public static JsonDocument? PollEvents(IntPtr handle, int max = 64)
    {
        var json = TakeString(ls_poll_events(handle, max));
        return string.IsNullOrEmpty(json) ? null : JsonDocument.Parse(json);
    }
}

internal sealed record DeviceItem(
    string Fingerprint,
    string Alias,
    string Host,
    ushort Port,
    string DeviceType,
    bool Paired)
{
    public string Display => $"{Alias}{(Paired ? " ★" : "")}";
    public string Detail => $"{Host}:{Port} · {DeviceType}";

    public static DeviceItem? FromJson(JsonElement el)
    {
        if (!el.TryGetProperty("fingerprint", out var fp) || fp.ValueKind != JsonValueKind.String)
            return null;
        return new DeviceItem(
            fp.GetString() ?? "",
            GetString(el, "alias", "未知设备"),
            GetString(el, "host", ""),
            el.TryGetProperty("port", out var p) && p.TryGetUInt16(out var port) ? port : (ushort)53317,
            GetString(el, "device_type", "Desktop"),
            el.TryGetProperty("paired", out var paired) && paired.ValueKind == JsonValueKind.True);
    }

    private static string GetString(JsonElement el, string key, string fallback) =>
        el.TryGetProperty(key, out var v) && v.ValueKind == JsonValueKind.String
            ? v.GetString() ?? fallback
            : fallback;
}

internal sealed record ReceiveRequest(
    string SessionId,
    string Alias,
    string Fingerprint,
    long Total,
    List<string> Files);
