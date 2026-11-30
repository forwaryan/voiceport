// External macOS observations for launch_performance.py. No product instrumentation.
#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>
#import <Security/AuthSession.h>
#include <libproc.h>
#include <sys/resource.h>
#include <sys/stat.h>

int vp_console(unsigned session) {
    SecuritySessionId actual;
    SessionAttributeBits attributes;
    struct stat console;
    if (geteuid() == 0 || getuid() != geteuid() || stat("/dev/console", &console) ||
        console.st_uid != geteuid() || SessionGetInfo(callerSecuritySession, &actual, &attributes) ||
        actual != session || (attributes & (sessionHasGraphicAccess | sessionIsRemote)) != sessionHasGraphicAccess)
        return 0;
    @autoreleasepool {
        NSDictionary *info = CFBridgingRelease(CGSessionCopyCurrentDictionary());
        return [info[@"kCGSSessionUserIDKey"] isEqual:@(getuid())] &&
               [info[@"kCGSessionOnConsoleKey"] isEqual:@YES] &&
               [info[@"kCGSessionLoginDoneKey"] isEqual:@YES] &&
               ![info[@"CGSSessionScreenIsLocked"] boolValue];
    }
}

int vp_can_observe(void) { return AXIsProcessTrusted(); }
int vp_can_click(void) { return CGPreflightPostEventAccess(); }

static id attribute(AXUIElementRef node, CFStringRef name) {
    CFTypeRef value = NULL;
    AXUIElementCopyAttributeValue(node, name, &value);
    return CFBridgingRelease(value);
}

static id status_item(pid_t pid) {
    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)app, 0.05);
    id extras = attribute((__bridge AXUIElementRef)app, kAXExtrasMenuBarAttribute);
    for (id item in extras ? attribute((__bridge AXUIElementRef)extras, kAXChildrenAttribute) : nil) {
        if ([attribute((__bridge AXUIElementRef)item, kAXIdentifierAttribute) isEqual:@"voiceport.menu-bar"])
            return item;
    }
    return nil;
}

static bool on_screen(AXUIElementRef element, pid_t pid, CGPoint *point) {
    pid_t actual;
    CGPoint origin;
    CGSize size;
    id position = attribute(element, kAXPositionAttribute);
    id bounds = attribute(element, kAXSizeAttribute);
    if (AXUIElementGetPid(element, &actual) || actual != pid || !position || !bounds ||
        !AXValueGetValue((__bridge AXValueRef)position, kAXValueCGPointType, &origin) ||
        !AXValueGetValue((__bridge AXValueRef)bounds, kAXValueCGSizeType, &size) ||
        !(size.width > 0 && size.height > 0)) return false;
    *point = CGPointMake(origin.x + size.width / 2, origin.y + size.height / 2);
    id system = CFBridgingRelease(AXUIElementCreateSystemWide());
    AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)system, 0.05);
    AXUIElementRef hit = NULL;
    AXUIElementCopyElementAtPosition((__bridge AXUIElementRef)system, point->x, point->y, &hit);
    return [CFBridgingRelease(hit) isEqual:(__bridge id)element];
}

// Return the posting timestamp immediately before mouse-up, or 0 if unavailable.
double vp_button(pid_t pid, unsigned session, int click) {
    @autoreleasepool {
        id item = status_item(pid);
        CGPoint point;
        if (!item || !on_screen((__bridge AXUIElementRef)item, pid, &point)) return 0;
        if (!click) return 1;
        if (!vp_console(session) || !vp_can_click()) return 0;
        id down = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventRightMouseDown, point, kCGMouseButtonRight));
        id up = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventRightMouseUp, point, kCGMouseButtonRight));
        if (!down || !up) return 0;
        CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)down);
        double started = clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1e9;
        CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)up);
        return started;
    }
}

// Require the live menu's enabled command, advertised press action and screen hit.
int vp_menu(pid_t pid, unsigned session, int action) {
    @autoreleasepool {
        id item = status_item(pid);
        if (!item) return 0;
        CFTypeRef shown = NULL;
        AXError result = AXUIElementCopyAttributeValue((__bridge AXUIElementRef)item,
                                                        kAXShownMenuUIElementAttribute, &shown);
        id menu = CFBridgingRelease(shown);
        if (action == 1) return result == kAXErrorNoValue || (result == kAXErrorSuccess && !menu);
        if (result != kAXErrorSuccess || !menu) return 0;
        if (action == 2) return vp_console(session) &&
            AXUIElementPerformAction((__bridge AXUIElementRef)menu, kAXCancelAction) == kAXErrorSuccess;
        for (id child in attribute((__bridge AXUIElementRef)menu, kAXChildrenAttribute)) {
            AXUIElementRef target = (__bridge AXUIElementRef)child;
            CGPoint point;
            if (![attribute(target, kAXTitleAttribute) isEqual:@"打开结果与设置…"] ||
                ![attribute(target, kAXEnabledAttribute) isEqual:@YES] || !on_screen(target, pid, &point)) continue;
            CFArrayRef actions = NULL;
            AXUIElementCopyActionNames(target, &actions);
            return [CFBridgingRelease(actions) containsObject:(__bridge id)kAXPressAction];
        }
        return 0;
    }
}

int vp_quiet(pid_t pid) {
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
        for (NSDictionary *window in windows) {
            if ([window[(__bridge NSString *)kCGWindowOwnerPID] intValue] == pid &&
                [window[(__bridge NSString *)kCGWindowLayer] intValue] < CGWindowLevelForKey(kCGMainMenuWindowLevelKey))
                return 0;
        }
        return windows != nil;
    }
}

int vp_usage(pid_t pid, uint64_t *values) {
    struct rusage_info_v4 sample;
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&sample)) return 0;
    values[0] = sample.ri_user_time + sample.ri_system_time;
    values[1] = sample.ri_pkg_idle_wkups;
    values[2] = sample.ri_interrupt_wkups;
    values[3] = sample.ri_resident_size;
    return 1;
}
