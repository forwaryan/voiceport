// External macOS observations for launch_performance.py. No product instrumentation.
#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>
#import <Security/AuthSession.h>
#include <errno.h>
#include <libproc.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/sysctl.h>

// Inspect kernel executable names without spawning the sandbox-incompatible setuid ps.
// A possibly truncated known name must be resolved, or the check fails closed.
int vp_running_app(const char *main, const char *test, const char *raw, int *operation) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    const char *names[] = {main, test, raw};
    for (int attempt = 0; attempt < 3; attempt++) {
        size_t bytes = 0;
        *operation = 1; // size
        if (sysctl(mib, 3, NULL, &bytes, NULL, 0)) return -(errno ? errno : EIO);
        *operation = 2; // allocation
        struct kinfo_proc *entries = malloc(bytes);
        if (!entries) return -ENOMEM;
        *operation = 3; // read
        size_t capacity = bytes;
        if (sysctl(mib, 3, entries, &bytes, NULL, 0)) {
            int error = errno ? errno : EIO;
            free(entries);
            if (error == ENOMEM && attempt < 2) continue;
            return -error;
        }
        *operation = 4; // validate snapshot
        int result = 0;
        bool self_seen = false;
        if (!bytes || bytes > capacity || bytes % sizeof(*entries)) result = -EIO;
        for (size_t i = 0; !result && i < bytes / sizeof(*entries); i++) {
            struct extern_proc *process = &entries[i].kp_proc;
            const char *comm = process->p_comm;
            size_t limit = sizeof(process->p_comm) - 1;
            size_t length = strnlen(comm, limit + 1);
            if (length > limit) { result = -EIO; break; }
            if (process->p_pid == getpid()) self_seen = true;
            for (size_t name = 0; name < sizeof(names) / sizeof(*names); name++) {
                if (!strcmp(comm, names[name])) { result = 1; break; }
                if (length != limit || strlen(names[name]) <= limit || strncmp(comm, names[name], limit)) continue;
                *operation = 5; // resolve a possibly truncated executable name
                char path[PROC_PIDPATHINFO_MAXSIZE];
                errno = 0;
                if (proc_pidpath(process->p_pid, path, sizeof(path)) <= 0) {
                    result = -(errno ? errno : EIO);
                    break;
                }
                const char *basename = strrchr(path, '/');
                if (!strcmp(basename ? basename + 1 : path, names[name])) { result = 1; break; }
                *operation = 4;
            }
        }
        free(entries);
        return result ? result : (self_seen ? 0 : -EIO);
    }
    return -ENOMEM;
}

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
        return [info[(__bridge NSString *)kCGSessionUserIDKey] isEqual:@(getuid())] &&
               [info[(__bridge NSString *)kCGSessionOnConsoleKey] isEqual:@YES] &&
               [info[(__bridge NSString *)kCGSessionLoginDoneKey] isEqual:@YES] &&
               ![info[@"CGSSessionScreenIsLocked"] boolValue];
    }
}

int vp_recording_cache_empty(void) {
    @autoreleasepool {
        NSString *home = NSHomeDirectory();
        if (!home.length) return 0;
        NSString *cache = [home stringByAppendingPathComponent:@"Library/Caches/io.voiceport.rust-recordings-v1"];
        struct stat entry;
        if (lstat(cache.fileSystemRepresentation, &entry)) return errno == ENOENT;
        if (!S_ISDIR(entry.st_mode)) return 0;
        NSArray *entries = [NSFileManager.defaultManager contentsOfDirectoryAtPath:cache error:NULL];
        return entries && entries.count == 0;
    }
}

int vp_can_observe(void) { return AXIsProcessTrusted(); }
int vp_can_click(void) { return CGPreflightPostEventAccess(); }

static double monotonic(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1e9; }

// All elements created below inherit the system object's timeout for this process.
typedef struct {
    AXUIElementRef system;
    double deadline;
    AXError error;
    CFStringRef operation;
} Query;

static bool budget(Query *q) {
    double remaining = q->deadline - monotonic();
    if (q->error || remaining <= 0) return false;
    q->error = AXUIElementSetMessagingTimeout(q->system, (float)remaining);
    if (q->error) q->operation = CFSTR("AXSetMessagingTimeout");
    return !q->error;
}

static id attribute(Query *q, AXUIElementRef node, CFStringRef name) {
    if (!budget(q)) return nil;
    CFTypeRef value = NULL;
    AXError result = AXUIElementCopyAttributeValue(node, name, &value);
    // Identifier and title are candidate filters. Separators and other
    // unrelated elements can legitimately omit either attribute.
    bool optional = CFEqual(name, kAXIdentifierAttribute) || CFEqual(name, kAXTitleAttribute);
    if (result != kAXErrorNoValue && !(optional && result == kAXErrorAttributeUnsupported)) {
        q->error = result;
        if (result) q->operation = name;
    }
    return CFBridgingRelease(value);
}

static bool owned_by(Query *q, AXUIElementRef element, pid_t pid) {
    pid_t actual;
    q->error = AXUIElementGetPid(element, &actual);
    if (q->error) q->operation = CFSTR("AXGetPid");
    return !q->error && actual == pid;
}

static id status_item(Query *q, pid_t pid) {
    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    id extras = attribute(q, (__bridge AXUIElementRef)app, kAXExtrasMenuBarAttribute);
    for (id item in extras ? attribute(q, (__bridge AXUIElementRef)extras, kAXChildrenAttribute) : nil) {
        if ([attribute(q, (__bridge AXUIElementRef)item, kAXIdentifierAttribute) isEqual:@"voiceport.menu-bar"])
            return item;
    }
    return nil;
}

static bool frame(Query *q, AXUIElementRef element, CGRect *rect) {
    id position = attribute(q, element, kAXPositionAttribute);
    id bounds = attribute(q, element, kAXSizeAttribute);
    return position && bounds && CFGetTypeID((__bridge CFTypeRef)position) == AXValueGetTypeID() &&
           CFGetTypeID((__bridge CFTypeRef)bounds) == AXValueGetTypeID() &&
           AXValueGetValue((__bridge AXValueRef)position, kAXValueCGPointType, &rect->origin) &&
           AXValueGetValue((__bridge AXValueRef)bounds, kAXValueCGSizeType, &rect->size) &&
           rect->size.width > 0 && rect->size.height > 0;
}

static bool on_screen(Query *q, AXUIElementRef element, pid_t pid, CGPoint *point) {
    CGRect rect;
    if (!owned_by(q, element, pid) || !frame(q, element, &rect) || !budget(q)) return false;
    *point = CGPointMake(CGRectGetMidX(rect), CGRectGetMidY(rect));
    AXUIElementRef hit = NULL;
    AXError result = AXUIElementCopyElementAtPosition(q->system, point->x, point->y, &hit);
    if (result != kAXErrorNoValue) {
        q->error = result;
        if (result) q->operation = CFSTR("AXHitAtPosition");
    }
    return [CFBridgingRelease(hit) isEqual:(__bridge id)element];
}

enum { BUTTON, CLOSED, OPEN, DISMISS, CLICK };

static bool send_click(Query *q, AXUIElementRef button, pid_t pid, unsigned session, double *posted) {
    CGPoint point;
    if (!on_screen(q, button, pid, &point) || !vp_can_click()) return false;
    id down = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventRightMouseDown, point, kCGMouseButtonRight));
    id up = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventRightMouseUp, point, kCGMouseButtonRight));
    if (!down || !up || !vp_console(session) || kill(pid, 0) || monotonic() >= q->deadline) return false;
    CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)down);
    *posted = monotonic();
    CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)up);
    return true;
}

static bool menu_state(Query *q, AXUIElementRef button, pid_t pid, unsigned session, int action, double *posted) {
    CGPoint point;
    if (!owned_by(q, button, pid)) return false;
    if (action == BUTTON) return on_screen(q, button, pid, &point);
    id shown = attribute(q, button, kAXShownMenuUIElementAttribute);
    if (q->error || monotonic() >= q->deadline) return false;
    if (action == CLOSED) return !shown;
    if (action == CLICK) return !shown && send_click(q, button, pid, session, posted);
    if (!shown) return false;
    AXUIElementRef menu = (__bridge AXUIElementRef)shown;
    if (CFGetTypeID(menu) != AXUIElementGetTypeID()) return false;
    if (!owned_by(q, menu, pid)) return false;
    if (action == DISMISS) {
        if (!budget(q)) return false;
        q->error = AXUIElementPerformAction(menu, kAXCancelAction);
        if (q->error) q->operation = CFSTR("AXCancel");
        return !q->error;
    }
    for (id child in attribute(q, menu, kAXChildrenAttribute)) {
        AXUIElementRef target = (__bridge AXUIElementRef)child;
        if (![attribute(q, target, kAXTitleAttribute) isEqual:@"打开结果与设置…"] ||
            ![attribute(q, target, kAXEnabledAttribute) isEqual:@YES] ||
            !on_screen(q, target, pid, &point) || !budget(q)) continue;
        CFArrayRef actions = NULL;
        q->error = AXUIElementCopyActionNames(target, &actions);
        if (q->error) q->operation = CFSTR("AXCopyActionNames");
        return [CFBridgingRelease(actions) containsObject:(__bridge id)kAXPressAction];
    }
    return false;
}

// 1 is a positive observation, 0 is pending, negative preserves the observation error.
int vp_menu(pid_t pid, unsigned session, int action, double deadline, double *posted,
            char *operation, size_t operation_size) {
    if (!vp_console(session)) return -1;
    @autoreleasepool {
        id system = CFBridgingRelease(AXUIElementCreateSystemWide());
        Query q = {.system = (__bridge AXUIElementRef)system, .deadline = deadline};
        id item = status_item(&q, pid);
        if (!item && action == BUTTON && q.error == kAXErrorInvalidUIElement) return 0;
        bool observed = item && menu_state(&q, (__bridge AXUIElementRef)item, pid, session, action, posted);
        if (q.error && q.operation && operation && operation_size)
            CFStringGetCString(q.operation, operation, operation_size, kCFStringEncodingASCII);
        return q.error ? q.error : observed;
    }
}

// 2 identifies the first-run panel, 1 confirms no ordinary window, 0 means occupied.
int vp_window(pid_t pid, double deadline) {
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
        if (!windows) return -1;
        bool occupied = false;
        for (NSDictionary *window in windows) {
            if ([window[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid ||
                [window[(__bridge NSString *)kCGWindowLayer] intValue] >= CGWindowLevelForKey(kCGMainMenuWindowLevelKey)) continue;
            occupied = true;
            NSString *title = window[(__bridge NSString *)kCGWindowName];
            if ([title isEqual:@"VoicePort · 首次使用与自检"]) return 2;
            NSDictionary *bounds = window[(__bridge NSString *)kCGWindowBounds];
            CGRect visible;
            if (title.length || !vp_can_observe() || !bounds ||
                !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &visible)) continue;
            id system = CFBridgingRelease(AXUIElementCreateSystemWide());
            id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
            Query q = {.system = (__bridge AXUIElementRef)system, .deadline = deadline};
            for (id candidate in attribute(&q, (__bridge AXUIElementRef)app, kAXWindowsAttribute)) {
                AXUIElementRef element = (__bridge AXUIElementRef)candidate;
                CGRect ax;
                if ([attribute(&q, element, kAXTitleAttribute) isEqual:@"VoicePort · 首次使用与自检"] &&
                    frame(&q, element, &ax) && CGRectEqualToRect(ax, visible)) return 2;
            }
            if (q.error) return q.error;
        }
        return !occupied;
    }
}

int vp_usage(pid_t pid, uint64_t *values, double *sampled) {
    struct rusage_info_v4 sample;
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&sample)) return 0;
    *sampled = monotonic();
    values[0] = sample.ri_user_time + sample.ri_system_time;
    values[1] = sample.ri_pkg_idle_wkups;
    values[2] = sample.ri_interrupt_wkups;
    values[3] = sample.ri_resident_size;
    return 1;
}
