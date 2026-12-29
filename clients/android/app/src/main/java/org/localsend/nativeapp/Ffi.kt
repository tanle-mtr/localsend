package org.localsend.nativeapp

object Ffi {
    init {
        System.loadLibrary("localsend_ffi")
    }

    external fun nativeStart(
        configDir: String,
        alias: String?,
        port: Int,
        destination: String?,
        deviceKind: Int,
    ): Long

    external fun nativeStop(handle: Long)
    external fun nativePollEvents(handle: Long, max: Int): String?
    external fun nativeStatus(handle: Long): String?
    external fun nativeSendFiles(handle: Long, fingerprint: String, pathsJson: String): Int
    external fun nativeSendText(handle: Long, fingerprint: String, text: String): Int
    external fun nativeDecideReceive(handle: Long, sessionId: String, decision: Int): Int
    external fun nativePairDevice(handle: Long, fingerprint: String): Int
    external fun nativeLastError(): String?
}
