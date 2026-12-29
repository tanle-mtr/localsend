#ifndef LOCALSEND_FFI_H
#define LOCALSEND_FFI_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct LsRuntime LsRuntime;

/* Return codes: 0 = ok, -1 = null handle, -2 = bad utf8/arg, -3 = runtime error, -4 = bad json */
#define LS_OK 0
#define LS_ERR_NULL -1
#define LS_ERR_ARG -2
#define LS_ERR_RUNTIME -3
#define LS_ERR_JSON -4

/* device_kind: 0 = desktop, 1 = mobile, 2 = headless.
   alias, destination may be NULL for defaults; port 0 means 53317.
   Returns NULL on failure; call ls_last_error() for details. */
LsRuntime* ls_start(const char* config_dir,
                    const char* alias,
                    uint16_t port,
                    const char* destination,
                    uint8_t device_kind);

void ls_stop(LsRuntime* ptr);

/* JSON array of events. Must be freed with ls_free_string(). */
char* ls_poll_events(LsRuntime* ptr, int32_t max);

/* JSON object with alias, fingerprint, port, destination, devices, transfers. */
char* ls_status(LsRuntime* ptr);

/* JSON array of discovered devices. */
char* ls_devices(LsRuntime* ptr);

/* paths_json: JSON array of absolute file paths. */
int32_t ls_send_files(LsRuntime* ptr, const char* fingerprint, const char* paths_json);
int32_t ls_send_text(LsRuntime* ptr, const char* fingerprint, const char* text);

/* decision: 1 = accept, 2 = decline, 3 = accept and pair */
int32_t ls_decide_receive(LsRuntime* ptr, const char* session_id, uint8_t decision);
int32_t ls_cancel_send(LsRuntime* ptr);
int32_t ls_pair_device(LsRuntime* ptr, const char* fingerprint);

/* Last error on the calling thread, or NULL. Must be freed with ls_free_string(). */
char* ls_last_error(void);

/* Frees any string returned by this library. */
void ls_free_string(char* ptr);

#ifdef __cplusplus
}
#endif

#endif /* LOCALSEND_FFI_H */
