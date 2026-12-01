// Reuse the existing status item hit test, Aqua validation and right-click driver.
#import "launch_performance.m"
#import <AppKit/AppKit.h>
#include <string.h>

unsigned vp_update_session(void) {
    SecuritySessionId session = 0;
    SessionAttributeBits attributes = 0;
    if (SessionGetInfo(callerSecuritySession, &session, &attributes) || !vp_console(session)) return 0;
    @autoreleasepool {
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
        if (![NSScreen mainScreen] || !windows.count) return 0;
        NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
        if (!front.active || [@[@"com.apple.loginwindow", @"com.apple.SecurityAgent",
                               @"com.apple.ScreenSaver.Engine"] containsObject:front.bundleIdentifier ?: @""]) return 0;
    }
    return session;
}

int vp_update_process(pid_t pid, const char *expected) {
    char path[PROC_PIDPATHINFO_MAXSIZE];
    return proc_pidpath(pid, path, sizeof(path)) > 0 && strcmp(path, expected) == 0;
}

static id optional_attribute(Query *q, AXUIElementRef node, CFStringRef name) {
    if (!budget(q)) return nil;
    CFTypeRef value = NULL;
    AXError rc = AXUIElementCopyAttributeValue(node, name, &value);
    if (rc != kAXErrorNoValue && rc != kAXErrorAttributeUnsupported) q->error = rc;
    return CFBridgingRelease(value);
}

static NSString *text_value(Query *q, AXUIElementRef node) {
    id value = optional_attribute(q, node, kAXValueAttribute);
    if (![value isKindOfClass:NSString.class]) value = optional_attribute(q, node, kAXTitleAttribute);
    return [value isKindOfClass:NSString.class] ? value : nil;
}

static NSArray *matching(Query *q, id start, CFStringRef attr, NSString *key) {
    NSMutableArray *pending = [NSMutableArray arrayWithObject:start];
    NSMutableArray *matches = [NSMutableArray array];
    unsigned count = 0;
    while (pending.count && budget(q)) {
        if (++count > 240) return @[];
        id element = pending.lastObject;
        [pending removeLastObject];
        if (CFGetTypeID((__bridge CFTypeRef)element) != AXUIElementGetTypeID()) return @[];
        AXUIElementRef node = (__bridge AXUIElementRef)element;
        id value = attr ? optional_attribute(q, node, attr) : text_value(q, node);
        if ([value isEqual:key]) [matches addObject:element];
        id children = optional_attribute(q, node, kAXChildrenAttribute);
        if ([children isKindOfClass:NSArray.class]) [pending addObjectsFromArray:children];
    }
    return pending.count || q->error ? @[] : matches;
}

static bool owned(AXUIElementRef node, pid_t pid) {
    pid_t actual;
    return node && AXUIElementGetPid(node, &actual) == kAXErrorSuccess && actual == pid;
}

static bool front_window(pid_t pid, CGRect rect) {
    if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != pid) return false;
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
    for (NSDictionary *window in windows) {
        if ([window[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid) continue;
        NSDictionary *bounds = window[(__bridge NSString *)kCGWindowBounds];
        CGRect actual;
        if (bounds && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &actual) &&
            CGRectEqualToRect(actual, rect)) return true;
    }
    return false;
}

static bool click(Query *q, AXUIElementRef target, pid_t pid, unsigned session) {
    CGPoint point;
    if (![attribute(q, target, kAXEnabledAttribute) isEqual:@YES] ||
        !on_screen(q, target, pid, &point) || !vp_can_click()) return false;
    id down = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventLeftMouseDown, point, kCGMouseButtonLeft));
    id up = CFBridgingRelease(CGEventCreateMouseEvent(NULL, kCGEventLeftMouseUp, point, kCGMouseButtonLeft));
    if (!down || !up || !vp_console(session) || kill(pid, 0) || !budget(q)) return false;
    CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)down);
    CGEventPost(kCGHIDEventTap, (__bridge CGEventRef)up);
    return true;
}

int vp_update_menu_open_page(pid_t pid, unsigned session, double deadline) {
    if (!vp_console(session) || !vp_can_observe()) return -1;
    @autoreleasepool {
        id system = CFBridgingRelease(AXUIElementCreateSystemWide());
        Query q = {(__bridge AXUIElementRef)system, deadline, kAXErrorSuccess};
        id item = status_item(&q, pid);
        id menu = item ? attribute(&q, (__bridge AXUIElementRef)item, kAXShownMenuUIElementAttribute) : nil;
        if (!owned((__bridge AXUIElementRef)menu, pid)) return q.error ?: 0;
        id children = attribute(&q, (__bridge AXUIElementRef)menu, kAXChildrenAttribute);
        id target = nil;
        bool saw_automatic = false;
        for (id row in children) {
            AXUIElementRef node = (__bridge AXUIElementRef)row;
            NSString *title = attribute(&q, node, kAXTitleAttribute);
            if ([title isEqual:@"自动检查更新"]) {
                if (saw_automatic || optional_attribute(&q, node, kAXMenuItemMarkCharAttribute)) return 0;
                saw_automatic = true;
            }
            if ([title isEqual:@"软件更新…"]) {
                if (target) return 0;
                target = row;
            }
        }
        return target && saw_automatic && click(&q, (__bridge AXUIElementRef)target, pid, session) ? 1 : (q.error ?: 0);
    }
}

// Mode 0 reads a page label, 1 clicks a page button, 2 clicks a button in
// the exact alert, and 3 confirms a page button is enabled and hit-testable.
int vp_update_ax(pid_t pid, unsigned session, double deadline, int mode, const char *name,
                 const char *dialog, char *output, size_t capacity) {
    if (!vp_console(session) || !vp_can_observe()) return -1;
    @autoreleasepool {
        id system = CFBridgingRelease(AXUIElementCreateSystemWide());
        id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
        Query q = {(__bridge AXUIElementRef)system, deadline, kAXErrorSuccess};
        NSArray *windows = attribute(&q, (__bridge AXUIElementRef)app, kAXWindowsAttribute);
        NSMutableArray *targets = [NSMutableArray array];
        NSString *key = [NSString stringWithUTF8String:name];
        for (id window in windows) {
            AXUIElementRef ref = (__bridge AXUIElementRef)window;
            CGRect rect;
            if (!owned(ref, pid) || !frame(&q, ref, &rect) || !front_window(pid, rect)) continue;
            if (mode == 2) {
                NSString *expected = [NSString stringWithUTF8String:dialog];
                if (![[optional_attribute(&q, ref, kAXTitleAttribute) ?: @"" description] isEqual:expected] &&
                    matching(&q, window, NULL, expected).count != 1) continue;
                [targets addObjectsFromArray:matching(&q, window, kAXTitleAttribute, key)];
            } else {
                NSArray *pages = matching(&q, window, kAXIdentifierAttribute, @"voiceport.update.page");
                if (pages.count != 1) continue;
                [targets addObjectsFromArray:matching(&q, pages[0], kAXIdentifierAttribute, key)];
            }
        }
        if (q.error || targets.count != 1) return q.error ?: 0;
        AXUIElementRef element = (__bridge AXUIElementRef)targets[0];
        if (!owned(element, pid)) return 0;
        if (mode != 0) {
            if (![optional_attribute(&q, element, kAXRoleAttribute) isEqual:(__bridge NSString *)kAXButtonRole]) return 0;
            if (mode == 3) {
                CGPoint point;
                return [attribute(&q, element, kAXEnabledAttribute) isEqual:@YES] && on_screen(&q, element, pid, &point);
            }
            return click(&q, element, pid, session) ? 1 : (q.error ?: 0);
        }
        NSString *value = text_value(&q, element) ?: @"";
        return !q.error && [value getCString:output maxLength:capacity encoding:NSUTF8StringEncoding];
    }
}
