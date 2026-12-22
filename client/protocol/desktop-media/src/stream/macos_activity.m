// macOS App Nap and timer-coalescing inhibition during active streams (nightjar#274),
// plus Input Monitoring permission checks for raw HID gamepads (nightjar#336).
// Compiled with `-fobjc-arc -Wall -Werror -mmacosx-version-min=13.0`.

#import <TargetConditionals.h>
#import <Foundation/Foundation.h>
#if !TARGET_OS_IPHONE
#import <AVFoundation/AVFoundation.h>
#import <CoreGraphics/CGSession.h>
#import <IOKit/hidsystem/IOHIDLib.h>
#include <os/lock.h>
#include <stdbool.h>
#include <stdint.h>
#include <dispatch/dispatch.h>
#endif

void *nj_begin_latency_activity(void) {
    @autoreleasepool {
        NSActivityOptions options =
            NSActivityUserInitiated | NSActivityLatencyCritical;
        id<NSObject> token = [[NSProcessInfo processInfo]
            beginActivityWithOptions:options
                              reason:@"Low-latency game and audio streaming"];
        if (!token) {
            return NULL;
        }
        return (__bridge_retained void *)token;
    }
}

void nj_end_latency_activity(void *token_ptr) {
    if (!token_ptr) {
        return;
    }
    @autoreleasepool {
        id<NSObject> token = (__bridge_transfer id<NSObject>)token_ptr;
        [[NSProcessInfo processInfo] endActivity:token];
    }
}

#if !TARGET_OS_IPHONE
int32_t nj_macos_input_monitoring_access(void) {
    return (int32_t)IOHIDCheckAccess(kIOHIDRequestTypeListenEvent);
}

bool nj_macos_request_input_monitoring_access(void) {
    return IOHIDRequestAccess(kIOHIDRequestTypeListenEvent);
}

typedef void (*nj_mic_access_callback)(void);

static os_unfair_lock g_mic_access_lock = OS_UNFAIR_LOCK_INIT;
static bool g_mic_access_in_flight = false;
// Fallback result recorded by the async TCC completion handler only if AVFoundation's
// live authorization status is still NotDetermined when the callback runs:
// 0 = none/pending, 2 = denied, 3 = authorized.
static int32_t g_mic_access_completion_result = 0;
static nj_mic_access_callback g_mic_access_wake = NULL;

// AVAuthorizationStatus for audio: 0 notDetermined, 1 restricted, 2 denied, 3 authorized.
int32_t nj_macos_microphone_status(void) {
    @autoreleasepool {
        int32_t live = (int32_t)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        if (live != 0) {
            os_unfair_lock_lock(&g_mic_access_lock);
            g_mic_access_completion_result = 0;
            os_unfair_lock_unlock(&g_mic_access_lock);
            return live;
        }
        os_unfair_lock_lock(&g_mic_access_lock);
        bool in_flight = g_mic_access_in_flight;
        int32_t completed = g_mic_access_completion_result;
        os_unfair_lock_unlock(&g_mic_access_lock);
        if (in_flight) {
            return 0;
        }
        return completed;
    }
}

// Starts an asynchronous microphone TCC request without blocking the calling thread
// (AppKit/SDL main loop). Concurrent requests are deduplicated while a prompt is in flight.
// When the completion handler fires, `on_complete` (if non-NULL) is invoked to wake the
// poller. Returns the current non-blocking status (0 notDetermined/pending, 1 restricted,
// 2 denied, 3 authorized).
int32_t nj_macos_request_microphone_access_async(nj_mic_access_callback on_complete) {
    @autoreleasepool {
        int32_t live = (int32_t)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        if (live != 0) {
            os_unfair_lock_lock(&g_mic_access_lock);
            g_mic_access_completion_result = 0;
            os_unfair_lock_unlock(&g_mic_access_lock);
            return live;
        }

        bool should_request = false;
        int32_t immediate = 0;
        os_unfair_lock_lock(&g_mic_access_lock);
        if (on_complete != NULL) {
            g_mic_access_wake = on_complete;
        }
        if (g_mic_access_in_flight) {
            immediate = 0;
        } else if (g_mic_access_completion_result != 0) {
            immediate = g_mic_access_completion_result;
        } else {
            g_mic_access_in_flight = true;
            g_mic_access_completion_result = 0;
            should_request = true;
            immediate = 0;
        }
        os_unfair_lock_unlock(&g_mic_access_lock);

        if (!should_request) {
            return immediate;
        }

        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                                 completionHandler:^(BOOL granted) {
            @autoreleasepool {
                int32_t live_after =
                    (int32_t)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
                int32_t resolved = granted ? 3 : 2;
                nj_mic_access_callback wake = NULL;
                os_unfair_lock_lock(&g_mic_access_lock);
                // Prefer live AVFoundation status once determined so a future `tccutil reset`
                // is never masked by a stale cached result.
                g_mic_access_completion_result = (live_after == 0) ? resolved : 0;
                g_mic_access_in_flight = false;
                wake = g_mic_access_wake;
                os_unfair_lock_unlock(&g_mic_access_lock);
                if (wake != NULL) {
                    wake();
                }
            }
        }];

        // Re-read without blocking in case AVFoundation completed synchronously.
        return nj_macos_microphone_status();
    }
}

typedef void (*nj_lock_callback)(int32_t locked);
static id nj_lock_observers[2];
static nj_lock_callback nj_lock_cb;

// Screen lock/unlock via DistributedNotificationCenter (the same names loginwindow posts).
// The callback fires on the main queue; delivery needs the main run loop to pump, which the
// device check must confirm (see session_lock.rs).
void nj_macos_install_lock_observers(nj_lock_callback callback) {
    NSDistributedNotificationCenter *center = [NSDistributedNotificationCenter defaultCenter];
    // Idempotent: a reconnect that installs without the previous handle being
    // dropped first must not leak/overwrite the prior observer tokens.
    for (int i = 0; i < 2; i++) {
        if (nj_lock_observers[i]) {
            [center removeObserver:nj_lock_observers[i]];
            nj_lock_observers[i] = nil;
        }
    }
    nj_lock_cb = callback;
    nj_lock_observers[0] = [center addObserverForName:@"com.apple.screenIsLocked"
                                               object:nil
                                                queue:[NSOperationQueue mainQueue]
                                           usingBlock:^(NSNotification *note) {
                                               if (nj_lock_cb) nj_lock_cb(1);
                                           }];
    nj_lock_observers[1] = [center addObserverForName:@"com.apple.screenIsUnlocked"
                                               object:nil
                                                queue:[NSOperationQueue mainQueue]
                                           usingBlock:^(NSNotification *note) {
                                               if (nj_lock_cb) nj_lock_cb(0);
                                           }];
    // Seed the current state: the observers above only fire on transitions, so a
    // session that starts already locked would never learn it. Querying after
    // registering means a transition in between queues before this block, and
    // the seed (dispatched last, with the current state) wins. A NULL dictionary
    // means no GUI session, so seed nothing (the Rust default stands).
    CFDictionaryRef session = CGSessionCopyCurrentDictionary();
    if (session != NULL) {
        NSNumber *v = (__bridge NSNumber *)CFDictionaryGetValue(session, CFSTR("CGSSessionScreenIsLocked"));
        BOOL locked = v.boolValue;
        CFRelease(session);
        dispatch_async(dispatch_get_main_queue(), ^{
            if (nj_lock_cb) nj_lock_cb(locked ? 1 : 0);
        });
    }
}

void nj_macos_remove_lock_observers(void) {
    NSDistributedNotificationCenter *center = [NSDistributedNotificationCenter defaultCenter];
    for (int i = 0; i < 2; i++) {
        if (nj_lock_observers[i]) {
            [center removeObserver:nj_lock_observers[i]];
            nj_lock_observers[i] = nil;
        }
    }
    nj_lock_cb = NULL;
}
#endif
