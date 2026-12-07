#import <AppKit/AppKit.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <unistd.h>

static SCWindow *ownWindow(SCShareableContent *content, CGWindowID windowID) {
    for (SCWindow *window in content.windows) {
        if (window.windowID == windowID && window.owningApplication.processID == getpid()) return window;
    }
    return nil;
}

// With a backdrop ID, compose only the two explicitly selected fixture windows.
// Crop to the target plus 16 points inside the synthetic backing, including its edge witness.
int voiceport_capture_window(uint32_t windowID, uint32_t backingID, const char *path) {
    NSString *output = [NSString stringWithUTF8String:path];
    __block int result = -1;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [SCShareableContent getCurrentProcessShareableContentWithCompletionHandler:
        ^(SCShareableContent *content, NSError *error) {
            void (^fail)(int, NSString *) = ^(int code, NSString *reason) {
                fprintf(stderr, "fixture capture %u backing %u: %s\n", windowID, backingID, reason.UTF8String);
                result = code;
                dispatch_semaphore_signal(done);
            };
            if (error) { fail(2, error.description); return; }
            SCWindow *target = ownWindow(content, windowID);
            if (!target) { fail(3, @"exact fixture window missing"); return; }
            SCContentFilter *filter;
            SCScreenshotConfiguration *config = [SCScreenshotConfiguration new];
            config.showsCursor = NO;
            config.includeChildWindows = NO;
            config.ignoreShadows = YES;
            if (backingID) {
                SCWindow *backing = ownWindow(content, backingID);
                CGRect region = CGRectInset(target.frame, -16., -16.);
                if (!target.isOnScreen || !backing.isOnScreen || !CGRectContainsRect(backing.frame, region)) {
                    fail(7, @"two owned on-screen windows do not cover the bounded sample"); return;
                }
                SCDisplay *display = nil;
                for (SCDisplay *candidate in content.displays) {
                    if (CGRectContainsRect(candidate.frame, region)) { display = candidate; break; }
                }
                if (!display) { fail(8, @"no process-shareable display fully contains the crop"); return; }
                filter = [[SCContentFilter alloc] initWithDisplay:display includingWindows:@[target, backing]];
                filter.includeMenuBar = NO;
                config.sourceRect = CGRectOffset(region, -display.frame.origin.x, -display.frame.origin.y);
                config.width = (NSInteger)llround(region.size.width * filter.pointPixelScale);
                config.height = (NSInteger)llround(region.size.height * filter.pointPixelScale);
                fprintf(stdout, "pair target=%u backing=%u crop=%s width=%ld height=%ld\n",
                        windowID, backingID, NSStringFromRect(config.sourceRect).UTF8String,
                        (long)config.width, (long)config.height);
            } else {
                filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
                config.ignoreClipping = YES;
            }
            [SCScreenshotManager captureScreenshotWithFilter:filter configuration:config
                completionHandler:^(SCScreenshotOutput *capture, NSError *captureError) {
                    CGImageRef image = capture.sdrImage;
                    if (!image) { fail(4, captureError.description ?: @"image missing"); return; }
                    if (backingID && (CGImageGetWidth(image) != config.width || CGImageGetHeight(image) != config.height)) {
                        fail(9, @"composited capture does not match the bounded crop"); return;
                    }
                    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:image];
                    NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                    result = [png writeToFile:output options:NSDataWritingWithoutOverwriting error:nil] ? 0 : 5;
                    dispatch_semaphore_signal(done);
                }];
        }];
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:12];
    while (dispatch_semaphore_wait(done, DISPATCH_TIME_NOW) != 0) {
        if (deadline.timeIntervalSinceNow <= 0) return 6;
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.025]];
    }
    return result;
}

int voiceport_front_of(uint32_t target, uint32_t backing) {
    CFArrayRef above = CGWindowListCreate(kCGWindowListOptionOnScreenAboveWindow, backing);
    if (!above) return 0;
    // CGWindowListCreate stores each numeric window ID in a pointer-sized slot.
    bool found = CFArrayContainsValue(above, CFRangeMake(0, CFArrayGetCount(above)), (const void *)(uintptr_t)target);
    CFRelease(above);
    return found;
}
