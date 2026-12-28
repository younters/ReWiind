// Test the macOS Bluetooth bridge without contacting the local radio.
// Substitute the three IOBluetooth entry points in this test process only.
// A device records requests to open its control channel without doing I/O.
#import <objc/runtime.h>
#import "../blood/pkg/program/macos.m"
#include <assert.h>

extern void rewiind_screens_remote_command(uint32_t, uint32_t);
static int searches, cancels, opens, subscriptions, unsubscribes;
@interface TestRadio : NSObject
@property(weak) id delegate;
@property BOOL updateNewDeviceNames, isConnected, isPaired;
@property int inquiryLength;
@property(copy) NSString *name, *addressString;
@end
@implementation TestRadio
- (void)clearFoundDevices {
}
- (IOReturn)start {
    searches++;
    return kIOReturnSuccess;
}
- (IOReturn)stop {
    cancels++;
    return kIOReturnSuccess;
}
- (void)unregister {
    unsubscribes++;
}
- (IOReturn)openL2CAPChannelAsync:(id *)out withPSM:(uint16_t)psm withConfiguration:(id)conf delegate:(id)obj {
    assert(psm == 0x11);
    ++opens;
    return kIOReturnSuccess;
}
@end

static TestRadio *paired, *asleep;
static id knownDevices(id self, SEL sel) { return @[ paired, asleep ]; }
static id subscribe(id self, SEL sel, id obj, SEL callback) {
    assert(callback == @selector(deviceConnected:device:));
    ++subscriptions;
    return [TestRadio new];
}
static id testInquiry(id self, SEL sel, id who) {
    TestRadio *i = [TestRadio new];
    i.delegate = who;
    return i;
}
static void stub(const char *owner, SEL selector, IMP replacement) {
    Method orig = class_getClassMethod(objc_getClass(owner), selector);
    assert(orig);
    method_setImplementation(orig, replacement);
}

static void pollManager(void *handle) {
    uint32_t n;
    size_t length;
    uint8_t contents[1024];
    rewiind_bt_poll(handle, &n, contents, sizeof contents, &length);
}

int main(void) {
    @autoreleasepool {
        stub("IOBluetoothDevice", @selector(pairedDevices), (IMP)knownDevices);
        stub("IOBluetoothDevice", @selector(registerForConnectNotifications:selector:), (IMP)subscribe);
        stub("IOBluetoothDeviceInquiry", @selector(inquiryWithDelegate:), (IMP)testInquiry);
        // Only the paired Remote that is already connected should be opened.
        paired = [TestRadio new];
        paired.name = @"Nintendo RVL-CNT-01-TR";
        paired.addressString = @"Mock A";
        paired.isConnected = paired.isPaired = YES;
        asleep = [TestRadio new];
        asleep.name = @"Nintendo RVL-CNT-01";
        asleep.addressString = @"Mock B";
        asleep.isPaired = YES;
        void *handle = rewiind_bt_start();
        ReWiindBluetooth *bt = (__bridge ReWiindBluetooth *)handle;
        assert(subscriptions == 1 && opens == 1 && searches == 0 && bt.byAddress.count == 1);
        [bt deviceConnected:nil device:(id)paired];
        assert(opens == 1);
        [bt deviceConnected:nil device:(id)asleep];
        assert(opens == 2 && bt.byAddress.count == 2);
        // Listen for paired devices even when a search is not running.
        pollManager(handle);
        assert(searches == 0);
        rewiind_screens_remote_command(1, 0);
        pollManager(handle);
        pollManager(handle);
        assert(searches == 1 && cancels == 0);
        // Cancel without closing the Remotes that are already playing.
        id old = bt.inquiry;
        rewiind_screens_remote_command(0, 0);
        pollManager(handle);
        assert(cancels == 1 && !bt.inquiry && bt.byAddress.count == 2);
        TestRadio *late = [TestRadio new];
        late.name = asleep.name;
        late.addressString = @"Mock C";
        late.isPaired = YES;
        [bt deviceInquiryDeviceFound:old device:(id)late];
        assert(opens == 2);
        rewiind_bt_stop(handle);
        assert(unsubscribes == 1 && bt.byAddress.count == 0);
        // The window can ask for Sync before the new session begins.
        rewiind_screens_remote_command(1, 0);
        handle = rewiind_bt_start();
        assert(searches == 1 && opens == 3);
        pollManager(handle);
        assert(searches == 2);
        rewiind_bt_stop(handle);
        assert(unsubscribes == 2 && cancels == 2);
        rewiind_screens_remote_command(0, 0);
        puts("macOS passive reconnect, explicit Sync, cancellation and session handoff passed");
    }
}
