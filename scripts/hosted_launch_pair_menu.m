// Item 211 one-time fixture and diagnostic-only wrapper around the frozen AX probe.
#import <AppKit/AppKit.h>

#ifdef VP_HOSTED_AX
#import <ApplicationServices/ApplicationServices.h>
#include <libproc.h>
#include <string.h>

typedef void (*Trace)(const char *stage, int result, double elapsed_ms);
static Trace trace;
static pid_t expected_pid;

static double trace_now(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1e9; }
static void record(const char *stage, int result, double started) {
    if (trace) trace(stage, result, (trace_now() - started) * 1000);
}

static AXError traced_timeout(AXUIElementRef element, float seconds) {
    double started = trace_now();
    AXError result = AXUIElementSetMessagingTimeout(element, seconds);
    record("AXSetMessagingTimeout", result, started);
    return result;
}

static AXError traced_attribute(AXUIElementRef element, CFStringRef name, CFTypeRef *value) {
    double started = trace_now();
    AXError result = AXUIElementCopyAttributeValue(element, name, value);
    char stage[48];
    if (!CFStringGetCString(name, stage, sizeof(stage), kCFStringEncodingASCII))
        strcpy(stage, "AXAttribute");
    record(stage, result, started);
    return result;
}

static AXError traced_owner(AXUIElementRef element, pid_t *pid) {
    double started = trace_now();
    AXError result = AXUIElementGetPid(element, pid);
    record("AXGetPid", result, started);
    if (result == kAXErrorSuccess) record("owner_matches", *pid == expected_pid, started);
    return result;
}

static AXError traced_hit(AXUIElementRef element, float x, float y, AXUIElementRef *hit) {
    double started = trace_now();
    AXError result = AXUIElementCopyElementAtPosition(element, x, y, hit);
    record("AXHitAtPosition", result, started);
    return result;
}

#define AXUIElementSetMessagingTimeout traced_timeout
#define AXUIElementCopyAttributeValue traced_attribute
#define AXUIElementGetPid traced_owner
#define AXUIElementCopyElementAtPosition traced_hit
#include "launch_performance.m"

// Physical executable, registered bundle, registered executable, and AppKit launch completion.
unsigned vp_fixture_identity(pid_t pid, const char *bundle, const char *binary) {
    @autoreleasepool {
        char executable[PROC_PIDPATHINFO_MAXSIZE];
        unsigned result = proc_pidpath(pid, executable, sizeof(executable)) > 0 &&
                          !strcmp(executable, binary) ? 1 : 0;
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (app.terminated || ![app.bundleIdentifier isEqualToString:@"org.voiceport.synthetic.launchpair"])
            return result;
        if ([app.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:@(bundle)]) result |= 2;
        if ([app.executableURL.URLByResolvingSymlinksInPath.path isEqualToString:@(binary)]) result |= 4;
        if (app.finishedLaunching) result |= 8;
        return result;
    }
}

static id unique_child(Query *q, AXUIElementRef parent, CFStringRef name, NSString *expected,
                        const char *stage) {
    id match = nil;
    int count = 0;
    double started = trace_now();
    id children = attribute(q, parent, kAXChildrenAttribute);
    if (children && ![children isKindOfClass:NSArray.class]) return nil;
    for (id child in children) {
        if ([attribute(q, (__bridge AXUIElementRef)child, name) isEqual:expected]) {
            match = child;
            count++;
        }
        if (q->error || count > 1) break;
    }
    record(stage, count, started);
    return !q->error && count == 1 ? match : nil;
}

// Use the frozen probe's attributes, owner/geometry/hit checks and right-click dispatch.
// OPEN additionally binds the unique fixture target. PRESS is synthetic-only.
enum { PRESS = 5 };
static int fixture_action(pid_t pid, unsigned session, int action, double deadline, double *posted) {
    if (!vp_console(session) || !vp_can_observe() || !vp_can_click() || kill(pid, 0)) return -1;
    id system = CFBridgingRelease(AXUIElementCreateSystemWide());
    Query q = {.system = (__bridge AXUIElementRef)system, .deadline = deadline};
    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    id extras = attribute(&q, (__bridge AXUIElementRef)app, kAXExtrasMenuBarAttribute);
    id item = extras ? unique_child(&q, (__bridge AXUIElementRef)extras, kAXIdentifierAttribute,
                                     @"voiceport.menu-bar", "status_matches") : nil;
    if (!item) return q.error;
    AXUIElementRef button = (__bridge AXUIElementRef)item;
    if (action == BUTTON || action == CLICK || action == CLOSED) {
        double started = trace_now();
        bool observed = menu_state(&q, button, pid, session, action, posted);
        record(action == BUTTON ? "button_on_screen" : action == CLICK ? "click_dispatched" : "menu_closed",
               observed, started);
        return q.error ? q.error : observed;
    }
    if (action != OPEN && action != PRESS) return -1;
    pid_t owner;
    q.error = AXUIElementGetPid(button, &owner);
    if (q.error || owner != pid) return q.error;
    id shown = attribute(&q, button, kAXShownMenuUIElementAttribute);
    if (!shown || CFGetTypeID((__bridge CFTypeRef)shown) != AXUIElementGetTypeID()) return q.error;
    AXUIElementRef menu = (__bridge AXUIElementRef)shown;
    q.error = AXUIElementGetPid(menu, &owner);
    if (q.error || owner != pid) return q.error;
    id match = unique_child(&q, menu, kAXTitleAttribute, @"打开结果与设置…", "target_matches");
    if (!match) return q.error;
    AXUIElementRef target = (__bridge AXUIElementRef)match;
    if (![attribute(&q, target, kAXEnabledAttribute) isEqual:@YES]) return q.error;
    CGPoint point;
    double started = trace_now();
    bool visible = on_screen(&q, target, pid, &point);
    record("target_on_screen", visible, started);
    if (!visible || !budget(&q)) return q.error;
    CFArrayRef actions = NULL;
    started = trace_now();
    q.error = AXUIElementCopyActionNames(target, &actions);
    record("AXCopyActionNames", q.error, started);
    if (![CFBridgingRelease(actions) containsObject:(__bridge id)kAXPressAction] || q.error) return q.error;
    if (action == OPEN) return 1;
    if (!vp_console(session) || !vp_can_observe() || !vp_can_click() || kill(pid, 0) || !budget(&q))
        return q.error ? q.error : -1;
    *posted = trace_now();
    q.error = AXUIElementPerformAction(target, kAXPressAction);
    record("AXPress", q.error, *posted);
    return q.error ? q.error : 1;
}

int vp_fixture_action(pid_t pid, unsigned session, int action, double deadline, double *posted, Trace callback) {
    if (!callback || ((action == CLICK || action == PRESS) && !posted)) return -1;
    @autoreleasepool {
        trace = callback;
        expected_pid = pid;
        int result = fixture_action(pid, session, action, deadline, posted);
        trace = NULL;
        return result;
    }
}

#else
#include <string.h>
#include <unistd.h>

@interface MenuProbe : NSObject <NSApplicationDelegate>
@property(strong) NSStatusItem *item;
@property(strong) NSMenu *menu;
@property(strong) NSMenuItem *menuTarget;
@property(copy) NSString *nonce;
@property BOOL ready;
@property BOOL menuTracking;
@end

@implementation MenuProbe
- (void)receipt:(const char *)stage {
    fprintf(stdout, "%s %s %d %llu\n", stage, self.nonce.UTF8String, getpid(),
            (unsigned long long)clock_gettime_nsec_np(CLOCK_MONOTONIC));
    fflush(stdout);
}

- (void)applicationDidFinishLaunching:(NSNotification *)unused {
    (void)unused;
    self.menu = [[NSMenu alloc] initWithTitle:@"Synthetic launch probe"];
    self.menu.autoenablesItems = NO;
    self.menuTarget = [self.menu addItemWithTitle:@"打开结果与设置…"
                                           action:@selector(testTarget:) keyEquivalent:@""];
    self.menuTarget.target = self;
    self.menuTarget.enabled = YES;
    self.item = [[NSStatusBar systemStatusBar] statusItemWithLength:28];
    NSStatusBarButton *button = self.item.button;
    if (!button) return;
    button.title = @"VP";
    button.accessibilityIdentifier = @"voiceport.menu-bar";
    button.target = self;
    button.action = @selector(openMenu:);
    [button sendActionOn:NSEventMaskRightMouseUp];
    dispatch_async(dispatch_get_main_queue(), ^{
        self.ready = YES;
        [self receipt:"ready"];
    });
}

- (void)testTarget:(id)sender {
    if (sender == self.menuTarget) [self receipt:"target_action"];
}

- (void)openMenu:(id)sender {
    NSEvent *event = NSApp.currentEvent;
    if (!self.ready || sender != self.item.button || event.type != NSEventTypeRightMouseUp) return;
    [self receipt:"right_mouse_up"];
    if (self.menuTracking) return;
    self.menuTracking = YES;
    [NSMenu popUpContextMenu:self.menu withEvent:event forView:self.item.button];
    self.menuTracking = NO;
}
@end

static int startup_failure(const char *reason) {
    fprintf(stderr, "fixture_startup:%s\n", reason);
    return 78;
}

int main(int argc, const char *argv[]) {
    if (argc != 2 || strlen(argv[1]) != 32 || strspn(argv[1], "0123456789abcdef") != 32)
        return startup_failure("invalid_arguments");
    @autoreleasepool {
        NSApplication *app = NSApplication.sharedApplication;
        // LSUIElement can already select the desired policy.
        if (app.activationPolicy != NSApplicationActivationPolicyAccessory) {
            if (![app setActivationPolicy:NSApplicationActivationPolicyAccessory])
                return startup_failure("activation_policy_rejected");
            if (app.activationPolicy != NSApplicationActivationPolicyAccessory)
                return startup_failure("activation_policy_unconfirmed");
        }
        __attribute__((objc_precise_lifetime)) MenuProbe *probe = [MenuProbe new];
        probe.nonce = @(argv[1]);
        app.delegate = probe;
        [app run];
    }
    return 0;
}
#endif
