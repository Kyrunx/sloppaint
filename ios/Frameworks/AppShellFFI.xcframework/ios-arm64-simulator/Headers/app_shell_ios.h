#ifndef SLOPPAINT_APP_SHELL_IOS_H
#define SLOPPAINT_APP_SHELL_IOS_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Initializes logging/event loop and launches `app_shell` via `winit` `UIApplication`.
int32_t sloppaint_ios_main(void);

#ifdef __cplusplus
}
#endif

#endif
