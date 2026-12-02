// One-time synthetic menu for the hosted launch pair preflight.
#import <AppKit/AppKit.h>

@interface MenuProbe : NSObject <NSApplicationDelegate>
@property(strong) NSStatusItem *item;
@property(strong) NSMenu *menu;
@end

@implementation MenuProbe
- (void)applicationDidFinishLaunching:(NSNotification *)unused {
    (void)unused;
    self.menu = [[NSMenu alloc] initWithTitle:@"Synthetic launch probe"];
    self.menu.autoenablesItems = NO;
    NSMenuItem *target = [self.menu addItemWithTitle:@"打开结果与设置…"
                                                action:@selector(testTarget:) keyEquivalent:@""];
    target.target = self;
    target.enabled = YES;
    self.item = [[NSStatusBar systemStatusBar] statusItemWithLength:28];
    self.item.button.title = @"VP";
    self.item.button.accessibilityIdentifier = @"voiceport.menu-bar";
    self.item.button.target = self;
    self.item.button.action = @selector(openMenu:);
    [self.item.button sendActionOn:NSEventMaskRightMouseUp];
}
- (void)testTarget:(id)sender { (void)sender; }
- (void)openMenu:(id)sender {
    (void)sender;
    NSEvent *event = NSApp.currentEvent;
    if (event.type != NSEventTypeRightMouseUp) return;
    fputs("right_mouse_up\n", stdout);
    fflush(stdout);
    [NSMenu popUpContextMenu:self.menu withEvent:event forView:self.item.button];
}
@end

int main(void) {
    @autoreleasepool {
        NSApplication *app = NSApplication.sharedApplication;
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];
        __attribute__((objc_precise_lifetime)) MenuProbe *probe = [MenuProbe new];
        app.delegate = probe;
        [app run];
    }
    return 0;
}
