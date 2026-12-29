package org.localsend.nativeapp

import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import androidx.activity.ComponentActivity
import androidx.compose.ui.platform.LocalContext
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import java.io.File
import java.util.UUID

data class DeviceItem(
    val fingerprint: String,
    val alias: String,
    val host: String,
    val port: Int,
    val paired: Boolean,
)

data class ReceiveRequest(
    val sessionId: String,
    val alias: String,
    val total: Long,
    val names: List<String>,
)

class MainActivity : ComponentActivity() {
    private var handle: Long = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val configDir = File(filesDir, "localsend").apply { mkdirs() }
        val downloads = File(getExternalFilesDir(null), "Downloads").apply { mkdirs() }
        handle = Ffi.nativeStart(
            configDir.absolutePath,
            android.os.Build.MODEL,
            53317,
            downloads.absolutePath,
            1,
        )
        setContent {
            MaterialTheme {
                NativeScreen(handle = handle, downloads = downloads.absolutePath)
            }
        }
    }

    override fun onDestroy() {
        if (handle != 0L) {
            Ffi.nativeStop(handle)
            handle = 0L
        }
        super.onDestroy()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NativeScreen(handle: Long, downloads: String) {
    val activity = LocalContext.current as? MainActivity
    var status by remember { mutableStateOf(if (handle != 0L) "运行中 · 正在发现设备…" else "启动失败") }
    var devices by remember { mutableStateOf(listOf<DeviceItem>()) }
    var selectedFp by remember { mutableStateOf<String?>(null) }
    var request by remember { mutableStateOf<ReceiveRequest?>(null) }
    var progressText by remember { mutableStateOf<String?>(null) }
    var progressFraction by remember { mutableStateOf(0f) }
    var message by remember { mutableStateOf("") }
    val logs = remember { mutableStateListOf<String>() }

    val pickFiles = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        val fp = selectedFp
        if (uris.isEmpty() || fp == null || activity == null) return@rememberLauncherForActivityResult
        activity.lifecycleScope.launch(Dispatchers.IO) {
            val cache = File(activity.cacheDir, "send").apply { mkdirs() }
            val paths = uris.mapNotNull { uri: Uri -> cacheFromUri(activity, uri, cache) }
            if (paths.isEmpty()) return@launch
            val json = JSONArray().apply { paths.forEach { put(it) } }.toString()
            val rc = Ffi.nativeSendFiles(handle, fp, json)
            if (rc != 0) logs.add("发送失败：${Ffi.nativeLastError() ?: rc}")
            else logs.add("开始发送 ${paths.size} 个文件")
        }
    }

    LaunchedEffect(handle) {
        if (handle == 0L) return@LaunchedEffect
        while (isActive) {
            val raw = withContext(Dispatchers.IO) { Ffi.nativePollEvents(handle, 64) }
            if (!raw.isNullOrBlank()) {
                runCatching {
                    val events = JSONArray(raw)
                    for (i in 0 until events.length()) {
                        val ev = events.getJSONObject(i)
                        when (ev.optString("type")) {
                            "ready" -> status = "运行中 · ${ev.optString("alias")} · 端口 ${ev.optInt("port")}"
                            "devices" -> {
                                val arr = ev.getJSONArray("devices")
                                val list = mutableListOf<DeviceItem>()
                                for (j in 0 until arr.length()) {
                                    val d = arr.getJSONObject(j)
                                    list.add(
                                        DeviceItem(
                                            fingerprint = d.optString("fingerprint"),
                                            alias = d.optString("alias", "未知设备"),
                                            host = d.optString("host"),
                                            port = d.optInt("port", 53317),
                                            paired = d.optBoolean("paired"),
                                        )
                                    )
                                }
                                devices = list
                                status = "运行中 · 发现 ${list.size} 台设备"
                                if (selectedFp != null && list.none { it.fingerprint == selectedFp }) {
                                    selectedFp = null
                                }
                            }
                            "receive_request" -> {
                                val names = mutableListOf<String>()
                                val files = ev.optJSONArray("files")
                                if (files != null) {
                                    for (j in 0 until minOf(files.length(), 5)) {
                                        names.add(files.getJSONObject(j).optString("name"))
                                    }
                                }
                                request = ReceiveRequest(
                                    sessionId = ev.optString("session_id"),
                                    alias = ev.optString("alias"),
                                    total = ev.optLong("total"),
                                    names = names,
                                )
                            }
                            "request_aborted" -> request = null
                            "progress" -> {
                                val bytes = ev.optLong("bytes")
                                val total = ev.optLong("total")
                                progressFraction = if (total > 0) (bytes.toFloat() / total).coerceIn(0f, 1f) else 0f
                                progressText = "${ev.optString("direction")} · ${ev.optString("alias")} · $bytes / $total"
                            }
                            "transfer_done" -> {
                                progressText = null
                                logs.add("${ev.optString("direction")} 完成：${if (ev.optBoolean("success")) "成功" else "失败"}")
                            }
                            "message" -> logs.add("来自 ${ev.optString("alias")}：${ev.optString("text")}")
                            "log", "error" -> logs.add(ev.optString("message"))
                        }
                    }
                }.onFailure { logs.add("事件解析失败：${it.message}") }
            }
            delay(200)
        }
    }

    fun decide(value: Int) {
        val req = request ?: return
        Ffi.nativeDecideReceive(handle, req.sessionId, value)
        request = null
    }

    Scaffold(topBar = { TopAppBar(title = { Text("LocalSend 原生版") }) }) { padding ->
        Column(
            modifier = Modifier.fillMaxSize().padding(padding).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(status, style = MaterialTheme.typography.bodyMedium)

            request?.let { req ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(12.dp)) {
                        Text("来自 ${req.alias} 的发送请求", fontWeight = FontWeight.Bold)
                        Text(req.names.joinToString("、"), style = MaterialTheme.typography.bodySmall)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(onClick = { decide(2) }) { Text("拒绝") }
                            Button(onClick = { decide(1) }) { Text("接受") }
                            OutlinedButton(onClick = { decide(3) }) { Text("接受并配对") }
                        }
                    }
                }
            }

            progressText?.let {
                Text(it, style = MaterialTheme.typography.bodySmall)
                LinearProgressIndicator(progress = { progressFraction }, modifier = Modifier.fillMaxWidth())
            }

            Text("附近设备（点击选择）", fontWeight = FontWeight.SemiBold)
            LazyColumn(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(devices, key = { it.fingerprint }) { device ->
                    val selected = device.fingerprint == selectedFp
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        onClick = { selectedFp = device.fingerprint },
                    ) {
                        Column(Modifier.padding(10.dp)) {
                            val suffix = (if (device.paired) " ★" else "") +
                                (if (selected) "  [已选中]" else "")
                            Text(device.alias + suffix)
                            Text("${device.host}:${device.port}", style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
            }

            OutlinedTextField(
                value = message,
                onValueChange = { message = it },
                label = { Text("发送文本消息") },
                modifier = Modifier.fillMaxWidth(),
                maxLines = 2,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = {
                    val fp = selectedFp
                    if (fp != null && message.isNotBlank()) {
                        Ffi.nativeSendText(handle, fp, message)
                        message = ""
                    } else logs.add("请先选择设备并输入文本")
                }) { Text("发送文本") }
                OutlinedButton(onClick = { pickFiles.launch(arrayOf("*/*")) }) { Text("选择文件并发送") }
                OutlinedButton(onClick = {
                    val fp = selectedFp
                    if (fp != null) Ffi.nativePairDevice(handle, fp)
                }) { Text("配对") }
            }
            Text("接收目录：$downloads", style = MaterialTheme.typography.bodySmall)
            Spacer(Modifier.height(4.dp))
            Text("日志", fontWeight = FontWeight.SemiBold)
            LazyColumn(modifier = Modifier.height(90.dp)) {
                items(logs.takeLast(30)) { Text(it, style = MaterialTheme.typography.bodySmall) }
            }
        }
    }
}

private fun cacheFromUri(activity: MainActivity, uri: Uri, dir: File): String? {
    var queriedName: String? = null
    try {
        activity.contentResolver.query(
            uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null
        )?.use { cursor ->
            if (cursor.moveToFirst()) {
                val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) queriedName = cursor.getString(idx)
            }
        }
    } catch (_: Exception) {
    }
    val name = queriedName ?: "${UUID.randomUUID()}.bin"
    val safe = name.replace(Regex("[^A-Za-z0-9._-]"), "_")
    val out = File(dir, "${UUID.randomUUID()}_$safe")
    val input = activity.contentResolver.openInputStream(uri) ?: return null
    input.use { src ->
        out.outputStream().use { dst -> src.copyTo(dst) }
    }
    return out.absolutePath
}
