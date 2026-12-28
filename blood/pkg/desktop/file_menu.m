// Each library or game process owns one window at a time. Cocoa tracks menus
// on the main thread, and the regular event pump collects the selection.
#import <AppKit/AppKit.h>
#include "file_menu.h"

@interface RWFileMenu : NSObject
@property (nonatomic, weak) NSWindow *window;
@property (nonatomic) NSMenu *previous;
@property (nonatomic) NSMenu *file;
@property (nonatomic) NSStatusItem *status;
@property (nonatomic) NSPanel *licenses;
@property (nonatomic) uint32_t flags;
@property (nonatomic) uint32_t pending;
@end

@implementation RWFileMenu

- (void)choose:(NSMenuItem *)item {
    self.pending = (uint32_t)item.tag;
}

- (void)closeWindow:(id)sender {
    if (NSApp.keyWindow && NSApp.keyWindow != self.window) {
        [NSApp.keyWindow performClose:sender];
    } else {
        self.pending = RW_CLOSE;
    }
}

- (void)about:(id)sender {
    NSString *version = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleShortVersionString"];
    NSMutableParagraphStyle *center = [[NSMutableParagraphStyle alloc] init];
    center.alignment = NSTextAlignmentCenter;
    NSMutableAttributedString *credits = [[NSMutableAttributedString alloc] initWithString:
        [NSString stringWithFormat:@"%s\n\nProject on GitHub", rw_about]
        attributes:@{NSForegroundColorAttributeName: NSColor.labelColor, NSParagraphStyleAttributeName: center}];
    [credits addAttribute:NSLinkAttributeName value:@(rw_site) range:[credits.string rangeOfString:@"Project on GitHub"]];
    [NSApp orderFrontStandardAboutPanelWithOptions:@{
        NSAboutPanelOptionApplicationName: @"ReWiind",
        NSAboutPanelOptionApplicationVersion: version ?: @"Development build",
        NSAboutPanelOptionVersion: @"",
        NSAboutPanelOptionCredits: credits
    }];
}

- (void)showLicenses:(id)sender {
    if (!self.licenses) {
        NSRect frame = NSMakeRect(0, 0, 580, 460);
        NSPanel *panel = [[NSPanel alloc] initWithContentRect:frame
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskResizable
            backing:NSBackingStoreBuffered defer:NO];
        panel.title = @"ReWiind Licenses";
        panel.contentMinSize = NSMakeSize(360, 240);
        panel.collectionBehavior = NSWindowCollectionBehaviorFullScreenAuxiliary;
        panel.releasedWhenClosed = NO;
        NSScrollView *scroll = [NSTextView scrollableTextView];
        scroll.frame = frame;
        scroll.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        NSTextView *view = (NSTextView *)scroll.documentView;
        view.editable = NO;
        view.textContainerInset = NSMakeSize(18, 18);
        for (size_t i = 0; i < sizeof rw_notices / sizeof *rw_notices; i++) {
            [view.textStorage appendAttributedString:[[NSAttributedString alloc]
                initWithString:[NSString stringWithFormat:@"%s\n\n", rw_notices[i].title]
                attributes:@{NSFontAttributeName: [NSFont boldSystemFontOfSize:16], NSForegroundColorAttributeName: NSColor.labelColor}]];
            [view.textStorage appendAttributedString:[[NSAttributedString alloc]
                initWithString:[NSString stringWithFormat:@"%s\n\n", rw_notices[i].text]
                attributes:@{NSFontAttributeName: [NSFont systemFontOfSize:13], NSForegroundColorAttributeName: NSColor.textColor}]];
        }
        panel.contentView = scroll;
        [panel center];
        self.licenses = panel;
    }
    [self.licenses makeKeyAndOrderFront:sender];
}

- (void)addInformation:(NSMenu *)menu {
    [menu addItemWithTitle:@"About ReWiind" action:@selector(about:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"Licenses…" action:@selector(showLicenses:) keyEquivalent:@""].target = self;
}

- (void)install:(NSWindow *)window {
    self.window = window;
    if (![NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleIconFile"]) {
        NSApp.applicationIconImage = [[NSImage alloc] initWithData:[NSData dataWithBytes:rw_icon length:sizeof rw_icon]];
    }
    self.previous = NSApp.mainMenu;
    self.flags = UINT32_MAX;
    NSMenu *bar = [[NSMenu alloc] initWithTitle:@""];
    NSMenu *app = [[NSMenu alloc] initWithTitle:@"ReWiind"];
    [bar addItemWithTitle:@"ReWiind" action:nil keyEquivalent:@""].submenu = app;
    [self addInformation:app];
    [app addItem:NSMenuItem.separatorItem];
    [app addItemWithTitle:@"Hide ReWiind" action:@selector(hide:) keyEquivalent:@"h"].target = NSApp;
    [app addItemWithTitle:@"Hide Others" action:@selector(hideOtherApplications:) keyEquivalent:@"h"].keyEquivalentModifierMask =
        NSEventModifierFlagCommand | NSEventModifierFlagOption;
    [app addItemWithTitle:@"Show All" action:@selector(unhideAllApplications:) keyEquivalent:@""].target = NSApp;
    [app addItem:NSMenuItem.separatorItem];
    NSMenuItem *quit = [app addItemWithTitle:@"Quit ReWiind" action:@selector(choose:) keyEquivalent:@"q"];
    quit.target = self;
    quit.tag = RW_CLOSE;
    self.file = [[NSMenu alloc] initWithTitle:@"File"];
    self.file.autoenablesItems = NO;
    [bar addItemWithTitle:@"File" action:nil keyEquivalent:@""].submenu = self.file;
    NSApp.mainMenu = bar;

    // A template keeps the Twin mark legible on light and dark menu bars.
    static const unsigned char twin[] = {
#embed "../../../docs/brand/twin.svg"
    };
    NSImage *mark = [[NSImage alloc] initWithData:[NSData dataWithBytes:twin length:sizeof twin]];
    mark.size = NSMakeSize(18, 18);
    mark.template = YES;
    self.status = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
    self.status.button.image = mark;
    if (!mark) self.status.button.title = @"R";
    self.status.button.toolTip = @"ReWiind";
    [self.status.button setAccessibilityLabel:@"ReWiind"];
}

- (void)addSection:(RWSection)section {
    if (!section.heading) return;
    if (@available(macOS 14.0, *)) {
        [self.file addItem:[NSMenuItem sectionHeaderWithTitle:@(section.heading)]];
    } else {
        [self.file addItemWithTitle:@(section.heading) action:nil keyEquivalent:@""].enabled = NO;
    }
    for (int i = 0; i < 2; i++) {
        RWItem entry = section.items[i];
        NSMenuItem *item = [self.file addItemWithTitle:@(entry.label) action:@selector(choose:) keyEquivalent:@""];
        item.target = self;
        item.tag = entry.command;
        item.enabled = !(self.flags & RW_LOCKED);
        item.state = entry.selected ? NSControlStateValueOn : NSControlStateValueOff;
    }
    [self.file addItem:NSMenuItem.separatorItem];
}

- (void)update:(uint32_t)flags {
    if (flags == self.flags) return;
    self.flags = flags;
    [self.file removeAllItems];
    [self addSection:rw_main_section(flags)];
    [self addSection:rw_home_section(flags)];
    if (flags & RW_HAS_DISPLAY) {
        NSMenuItem *item = [self.file addItemWithTitle:@"Display Settings…" action:@selector(choose:) keyEquivalent:@""];
        item.tag = RW_DISPLAY;
        item.enabled = !(flags & RW_LOCKED);
        item.target = self;
        item = [self.file addItemWithTitle:@"Controllers…" action:@selector(choose:) keyEquivalent:@""];
        item.tag = RW_CONTROLLERS;
        item.enabled = !(flags & RW_LOCKED);
        item.target = self;
        [self.file addItem:NSMenuItem.separatorItem];
    }
    [self addInformation:self.file];
    [self.file addItem:NSMenuItem.separatorItem];
    [self.file addItemWithTitle:@"Close Window" action:@selector(closeWindow:) keyEquivalent:@"w"].target = self;
    // NSMenu can only be attached to one owner at a time.
    self.status.menu = [self.file copy];
}

@end

static RWFileMenu *current;

// Independent of the session's App Nap token. A paused game can still need
// responsive timers while the display is free to sleep.
static id displayActivity;
void rewiind_desktop_keep_awake(bool on) {
    @autoreleasepool {
        if (on && !displayActivity) {
            displayActivity = [NSProcessInfo.processInfo
                beginActivityWithOptions:NSActivityIdleDisplaySleepDisabled
                reason:@"Playing a game"];
        } else if (!on && displayActivity) {
            [NSProcessInfo.processInfo endActivity:displayActivity];
            displayActivity = nil;
        }
    }
}

void rewiind_desktop_file_menu(uint64_t handle, uint32_t flags) {
    NSWindow *window = (__bridge NSWindow *)(void *)(uintptr_t)handle;
    if (current.window == window && current.flags == flags) return;
    @autoreleasepool {
        if (current.window != window) {
            current = [RWFileMenu new];
            [current install:window];
        }
        [current update:flags];
    }
}

uint32_t rewiind_desktop_menu_command(uint64_t handle) {
    if ((uintptr_t)(__bridge void *)current.window != handle) return 0;
    uint32_t value = current.pending;
    current.pending = 0;
    return value;
}

void rewiind_desktop_drop_menu(uint64_t handle) {
    if ((uintptr_t)(__bridge void *)current.window != handle) return;
    rewiind_desktop_keep_awake(false);
    @autoreleasepool {
        [NSStatusBar.systemStatusBar removeStatusItem:current.status];
        [current.licenses close];
        NSApp.mainMenu = current.previous;
        current = nil;
    }
}
