// "Send system keys" on macOS (system_keys/macos.rs): while the stream holds the keyboard, the
// Mac's own shortcuts go to the PC instead of acting on this Mac.
// Compiled with `-fobjc-arc -Wall -Werror -mmacosx-version-min=13.0`.
//
// The menu bar's Command shortcuts (Quit on Command+Q, Close on Command+W, Hide, Minimize) are
// this app's own: SDL puts a key in its queue in -[SDL3Application sendEvent:] before calling
// [super sendEvent:], and a local event monitor runs inside [super sendEvent:], ahead of the
// menu's key equivalents. A monitor that returns nil keeps the press from the menu after the
// stream has it. The monitor is scoped to the stream's own window: it never swallows Command
// keys for another window, a modal dialog, an attached sheet, a local text field or an active
// IME composition.
//
// The others (Command+Tab, Command+Space, Mission Control, Spaces, the screenshot keys, input
// sources) are WindowServer's global hot keys, which never reach an app while they are on.
// CGSSetGlobalHotKeyOperatingMode turns them off for the whole login session, not one window (SDL's
// Cocoa keyboard grab makes the same call, but only when built with SDL_MAC_NO_SANDBOX), and
// WindowServer turns them back on when this process ends. The call is private, so it is looked up
// at run time; without it they stay on. The mode read before disabling is saved and restored, and
// AppKit deactivation/termination observations hand the shortcuts back even if the stream's
// teardown does not run.

#import <AppKit/AppKit.h>
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef bool (*nj_menu_keys_held_fn)(void);
typedef void (*nj_macos_deactivate_fn)(void);

// The stream's window holding the keyboard, main thread only; weak so a deallocated window is
// never touched.
static __weak NSWindow *nj_held_window;
static id nj_menu_key_monitor;
static id nj_resign_active_observer;
static id nj_will_terminate_observer;
static id nj_resign_key_observer;

// Sets or clears the stream's window that the menu-key monitor is scoped to, on the main thread.
void nj_macos_set_held_window(void *ns_window) {
    if (ns_window == NULL) {
        nj_held_window = nil;
    } else {
        nj_held_window = (__bridge NSWindow *)ns_window;
    }
}

// Installs the monitor and AppKit observers once, on the main thread: a key press with Command
// held never reaches the menu bar while `held` says the stream holds the keyboard, the app is
// active and the press belongs to the stream's own key window outside text editing or an IME.
void nj_macos_install_menu_key_monitor(nj_menu_keys_held_fn held, nj_macos_deactivate_fn on_deactivate) {
    if (nj_menu_key_monitor || !held) {
        return;
    }
    nj_menu_key_monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskKeyDown
                                                                handler:^NSEvent *(NSEvent *event) {
        if ((event.modifierFlags & NSEventModifierFlagCommand) == 0 || !held()) {
            return event;
        }
        if (![NSApp isActive] || [NSApp modalWindow] != nil) {
            return event;
        }
        NSWindow *win = nj_held_window;
        if (win == nil || event.window != win || ![win isKeyWindow] || [win attachedSheet] != nil) {
            return event;
        }
        id fr = [win firstResponder];
        if (fr != nil && [fr isKindOfClass:[NSText class]]) {
            return event;
        }
        if (fr != nil && [fr conformsToProtocol:@protocol(NSTextInputClient)] &&
            [(id<NSTextInputClient>)fr hasMarkedText]) {
            return event;
        }
        return nil;
    }];

    NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
    nj_resign_active_observer = [center addObserverForName:NSApplicationWillResignActiveNotification
                                                    object:nil
                                                     queue:nil
                                                usingBlock:^(NSNotification *note) {
        (void)note;
        nj_held_window = nil;
        if (on_deactivate) {
            on_deactivate();
        }
    }];
    nj_will_terminate_observer = [center addObserverForName:NSApplicationWillTerminateNotification
                                                     object:nil
                                                      queue:nil
                                                 usingBlock:^(NSNotification *note) {
        (void)note;
        nj_held_window = nil;
        if (on_deactivate) {
            on_deactivate();
        }
    }];
    nj_resign_key_observer = [center addObserverForName:NSWindowDidResignKeyNotification
                                                 object:nil
                                                  queue:nil
                                             usingBlock:^(NSNotification *note) {
        NSWindow *win = nj_held_window;
        if (win != nil && note.object == (id)win) {
            nj_held_window = nil;
            if (on_deactivate) {
                on_deactivate();
            }
        }
    }];
    (void)nj_resign_active_observer;
    (void)nj_will_terminate_observer;
    (void)nj_resign_key_observer;
}

typedef int32_t (*nj_cgs_connection_fn)(void);
typedef int32_t (*nj_cgs_get_mode_fn)(int32_t connection, int32_t *mode);
typedef int32_t (*nj_cgs_set_mode_fn)(int32_t connection, int32_t mode);

static nj_cgs_connection_fn nj_cgs_connection;
static nj_cgs_get_mode_fn nj_cgs_get_mode;
static nj_cgs_set_mode_fn nj_cgs_set_mode;
static dispatch_once_t nj_cgs_once;

static void nj_load_cgs_symbols(void) {
    dispatch_once(&nj_cgs_once, ^{
        nj_cgs_connection = (nj_cgs_connection_fn)dlsym(RTLD_DEFAULT, "_CGSDefaultConnection");
        nj_cgs_get_mode = (nj_cgs_get_mode_fn)dlsym(RTLD_DEFAULT, "CGSGetGlobalHotKeyOperatingMode");
        nj_cgs_set_mode = (nj_cgs_set_mode_fn)dlsym(RTLD_DEFAULT, "CGSSetGlobalHotKeyOperatingMode");
    });
}

// Reads WindowServer's global hot-key mode. Returns 0 when done, -1 when the private calls are
// missing.
int32_t nj_macos_get_global_hotkeys_mode(int32_t *out_mode) {
    if (out_mode == NULL) {
        return -1;
    }
    nj_load_cgs_symbols();
    if (!nj_cgs_connection || !nj_cgs_get_mode) {
        return -1;
    }
    return nj_cgs_get_mode(nj_cgs_connection(), out_mode);
}

// Sets WindowServer's global hot-key mode (CGSGlobalHotKeyEnable is 0, CGSGlobalHotKeyDisable 1),
// from any thread. Returns 0 when done, -1 when this macOS lacks the calls, otherwise
// WindowServer's CGError.
int32_t nj_macos_set_global_hotkeys_mode(int32_t mode) {
    nj_load_cgs_symbols();
    if (!nj_cgs_connection || !nj_cgs_set_mode) {
        return -1;
    }
    return nj_cgs_set_mode(nj_cgs_connection(), mode);
}
