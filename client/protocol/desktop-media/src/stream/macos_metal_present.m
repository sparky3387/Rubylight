// Apple `CADisplayLink` latch timing for phase lock (#116) on macOS 14+ and iOS 16+.
// Compiled with `-fobjc-arc -Wall -Werror`.

#import <TargetConditionals.h>
#if TARGET_OS_IPHONE
#import <UIKit/UIKit.h>
#else
#import <AppKit/AppKit.h>
#endif
#import <Foundation/Foundation.h>
#import <QuartzCore/QuartzCore.h>
#include <os/lock.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct {
    double timestamp_secs;
    double target_timestamp_secs;
    double duration_secs;
    bool valid;
} NJDisplayLatch;

#if !TARGET_OS_IPHONE
// Avoid `@available(macOS 14.0, *)`: Rust links the final binary without Clang's
// `libclang_rt.osx.a`, leaving Clang's `___isPlatformVersionAtLeast` symbol undefined
// when targeting `-mmacosx-version-min=13.0`.
static bool nj_macos_14_or_newer(void) {
    NSOperatingSystemVersion version = { 14, 0, 0 };
    return [[NSProcessInfo processInfo] isOperatingSystemAtLeastVersion:version];
}
#endif

// --- CADisplayLink Latch Timing (macOS 14+, phase lock #116) ---

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
@interface NJDisplayLink : NSObject {
@public
    os_unfair_lock lock;
    NJDisplayLatch latest;
}
@property (nonatomic, strong) CADisplayLink *link;
- (void)onDisplayLink:(CADisplayLink *)sender;
@end

@implementation NJDisplayLink
- (instancetype)init {
    self = [super init];
    if (self) {
        lock = OS_UNFAIR_LOCK_INIT;
        latest.timestamp_secs = 0.0;
        latest.target_timestamp_secs = 0.0;
        latest.duration_secs = 0.0;
        latest.valid = false;
    }
    return self;
}

- (void)onDisplayLink:(CADisplayLink *)sender {
    double ts = sender.timestamp;
    double target = sender.targetTimestamp;
    double dur = sender.duration;
    if (dur <= 0.0 && target > ts) {
        dur = target - ts;
    }
    os_unfair_lock_lock(&lock);
    latest.timestamp_secs = ts;
    latest.target_timestamp_secs = target;
    latest.duration_secs = dur;
    latest.valid = (ts > 0.0 && target >= ts && dur > 0.0);
    os_unfair_lock_unlock(&lock);
}

- (void)dealloc {
    if (_link) {
        [_link invalidate];
        _link = nil;
    }
}
@end

void *nj_display_link_new(void *native_window) {
    @autoreleasepool {
        if (!native_window) {
            return NULL;
        }
#if TARGET_OS_IPHONE
        UIWindow *window = (__bridge UIWindow *)native_window;
        UIScreen *screen = window.windowScene.screen ?: window.screen;
        NJDisplayLink *holder = [NJDisplayLink new];
        CADisplayLink *link = screen
            ? [screen displayLinkWithTarget:holder selector:@selector(onDisplayLink:)]
            : [CADisplayLink displayLinkWithTarget:holder selector:@selector(onDisplayLink:)];
        if (!link) {
            return NULL;
        }
        NSInteger maxFps = screen ? screen.maximumFramesPerSecond : 60;
        if (maxFps > 60) {
            float maxF = (float)maxFps;
            link.preferredFrameRateRange = CAFrameRateRangeMake(60.0f, maxF, maxF);
        }
        [link addToRunLoop:[NSRunLoop mainRunLoop] forMode:NSRunLoopCommonModes];
        holder.link = link;
        return (__bridge_retained void *)holder;
#else
        if (nj_macos_14_or_newer()) {
            NSWindow *window = (__bridge NSWindow *)native_window;
            if (![window respondsToSelector:@selector(displayLinkWithTarget:selector:)]) {
                return NULL;
            }
            NJDisplayLink *holder = [NJDisplayLink new];
            CADisplayLink *link = [window displayLinkWithTarget:holder selector:@selector(onDisplayLink:)];
            if (!link) {
                return NULL;
            }
            NSScreen *screen = window.screen ?: [NSScreen mainScreen];
            NSInteger maxFps = screen ? screen.maximumFramesPerSecond : 60;
            if (maxFps > 60) {
                float maxF = (float)maxFps;
                link.preferredFrameRateRange = CAFrameRateRangeMake(60.0f, maxF, maxF);
            }
            [link addToRunLoop:[NSRunLoop mainRunLoop] forMode:NSRunLoopCommonModes];
            holder.link = link;
            return (__bridge_retained void *)holder;
        }
        return NULL;
#endif
    }
}

bool nj_display_link_latest(void *link_ptr, NJDisplayLatch *out) {
    if (!link_ptr || !out) {
        return false;
    }
    NJDisplayLink *holder = (__bridge NJDisplayLink *)link_ptr;
    os_unfair_lock_lock(&holder->lock);
    *out = holder->latest;
    os_unfair_lock_unlock(&holder->lock);
    return out->valid;
}

double nj_display_link_media_time(void) {
    return CACurrentMediaTime();
}

void nj_display_link_free(void *link_ptr) {
    @autoreleasepool {
        if (!link_ptr) {
            return;
        }
        NJDisplayLink *holder = (__bridge NJDisplayLink *)link_ptr;
        if (holder.link) {
            [holder.link invalidate];
            holder.link = nil;
        }
        (void)CFBridgingRelease(link_ptr);
    }
}
#pragma clang diagnostic pop
