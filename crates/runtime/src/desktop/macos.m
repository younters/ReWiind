// The macOS bridge keeps only what has no portable equivalent (spec 09 section 3):
// IOBluetooth for real Wii Remotes (spec 03f section 2), the Bluetooth permission text, and
// keeping App Nap off while a game runs.
#import <Foundation/Foundation.h>
#import <IOBluetooth/IOBluetooth.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <math.h>
#include <string.h>

// Embed an Info.plist section so standalone macOS desktop binaries declare
// Bluetooth usage for macOS's TCC permission prompt.
__attribute__((section("__TEXT,__info_plist"), used))
static const char alchemii_info_plist[] =
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"
    "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" "
    "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n"
    "<plist version=\"1.0\">\n"
    "<dict>\n"
    "  <key>NSBluetoothAlwaysUsageDescription</key>\n"
    "  <string>Alchemii uses Bluetooth to connect to Wii Remotes.</string>\n"
    "</dict>\n"
    "</plist>\n";

// -----------------------------------------------------------------------------
// IOBluetooth bridge for real Wii Remotes (spec 03f section 2)
// -----------------------------------------------------------------------------

enum {
    ALCHEMII_BT_EVENT_NONE = 0,
    ALCHEMII_BT_EVENT_CONNECTED = 1,
    ALCHEMII_BT_EVENT_REPORT = 2,
    ALCHEMII_BT_EVENT_DISCONNECTED = 3,
    ALCHEMII_BT_EVENT_LOG = 4,
};

@interface AlchemiiBtEvent : NSObject
@property (assign) int32_t kind;
@property (assign) uint32_t connId;
@property (strong) NSData *payload;
@end

@implementation AlchemiiBtEvent
@end

@class AlchemiiBluetooth;

@interface AlchemiiBtConnection : NSObject <IOBluetoothL2CAPChannelDelegate, IOBluetoothDevicePairDelegate>
@property (weak) AlchemiiBluetooth *manager;
@property (strong) IOBluetoothDevice *device;
@property (copy) NSString *addressKey;
@property (copy) NSString *deviceName;
@property (strong) IOBluetoothDevicePair *pair;
@property (strong) IOBluetoothL2CAPChannel *controlChannel;
@property (strong) IOBluetoothL2CAPChannel *dataChannel;
@property (assign) uint32_t connId;
@property (assign) BOOL triedHostPin;
@property (assign) BOOL ready;
@property (assign) BOOL closed;
@end

@interface AlchemiiBluetooth : NSObject <IOBluetoothDeviceInquiryDelegate>
@property (strong) IOBluetoothDeviceInquiry *inquiry;
@property (strong) NSMutableDictionary<NSString *, AlchemiiBtConnection *> *byAddress;
// Changed on the main thread and read by the thread that sends to Remotes: under its own lock.
@property (strong) NSMutableDictionary<NSNumber *, AlchemiiBtConnection *> *byId;
@property (strong) NSMutableArray<AlchemiiBtEvent *> *events;
@property (assign) uint32_t nextConnId;
@property (assign) BOOL stopped;
- (void)enqueueEvent:(int32_t)kind connId:(uint32_t)connId data:(NSData *)data;
- (void)enqueueLog:(NSString *)message;
- (void)connectionReady:(AlchemiiBtConnection *)conn;
- (void)connectionClosed:(AlchemiiBtConnection *)conn notifyRust:(BOOL)notify;
@end

static BOOL isWiiRemoteName(NSString *name) {
    return [name isEqualToString:@"Nintendo RVL-CNT-01"]
        || [name isEqualToString:@"Nintendo RVL-CNT-01-TR"];
}

static BOOL parseReversedAddressString(NSString *addrStr, BluetoothPINCode *pin) {
    if (!addrStr) { return NO; }
    unsigned int b[6] = {0};
    int matched = sscanf(
        addrStr.UTF8String,
        "%x-%x-%x-%x-%x-%x",
        &b[0], &b[1], &b[2], &b[3], &b[4], &b[5]
    );
    if (matched != 6) {
        matched = sscanf(
            addrStr.UTF8String,
            "%x:%x:%x:%x:%x:%x",
            &b[0], &b[1], &b[2], &b[3], &b[4], &b[5]
        );
    }
    if (matched != 6) { return NO; }
    for (int i = 0; i < 6; ++i) {
        pin->data[i] = (uint8_t)b[5 - i];
    }
    return YES;
}

@implementation AlchemiiBtConnection

- (void)openControlChannel {
    if (self.closed) { return; }
    IOBluetoothL2CAPChannel *channel = nil;
    IOReturn err = [self.device openL2CAPChannelAsync:&channel
                                              withPSM:0x0011
                                    withConfiguration:nil
                                             delegate:self];
    if (err != kIOReturnSuccess) {
        [self.manager enqueueLog:[NSString stringWithFormat:
            @"bluetooth: failed to open control L2CAP channel (0x11) for %@: %d",
            self.addressKey, (int)err]];
        [self teardownAndNotify:self.ready];
        return;
    }
    self.controlChannel = channel;
}

- (void)openDataChannel {
    if (self.closed) { return; }
    IOBluetoothL2CAPChannel *channel = nil;
    IOReturn err = [self.device openL2CAPChannelAsync:&channel
                                              withPSM:0x0013
                                    withConfiguration:nil
                                             delegate:self];
    if (err != kIOReturnSuccess) {
        [self.manager enqueueLog:[NSString stringWithFormat:
            @"bluetooth: failed to open data L2CAP channel (0x13) for %@: %d",
            self.addressKey, (int)err]];
        [self teardownAndNotify:self.ready];
        return;
    }
    self.dataChannel = channel;
}

- (void)start {
    if (self.device.isPaired) {
        [self openControlChannel];
        return;
    }
    self.pair = [IOBluetoothDevicePair pairWithDevice:self.device];
    self.pair.delegate = self;
    IOReturn err = [self.pair start];
    if (err != kIOReturnSuccess) {
        [self.manager enqueueLog:[NSString stringWithFormat:
            @"bluetooth: failed to start authentication for %@: %d",
            self.addressKey, (int)err]];
        [self teardownAndNotify:NO];
    }
}

- (void)teardownAndNotify:(BOOL)notify {
    if (self.closed) { return; }
    self.closed = YES;
    [self.pair stop];
    self.pair = nil;
    if (self.dataChannel) {
        [self.dataChannel setDelegate:nil];
        [self.dataChannel closeChannel];
        self.dataChannel = nil;
    }
    if (self.controlChannel) {
        [self.controlChannel setDelegate:nil];
        [self.controlChannel closeChannel];
        self.controlChannel = nil;
    }
    [self.manager connectionClosed:self notifyRust:notify];
}

// IOBluetoothDevicePairDelegate

- (void)devicePairingPINCodeRequest:(id)sender {
    IOBluetoothDevicePair *pair = (IOBluetoothDevicePair *)sender;
    BluetoothPINCode pin;
    memset(&pin, 0, sizeof(pin));
    BOOL havePin = NO;
    if (!self.triedHostPin) {
        // 1+2 temporary mode: remote's Bluetooth address bytes in reverse order.
        const BluetoothDeviceAddress *addr = [self.device getAddress];
        if (addr) {
            for (int i = 0; i < 6; ++i) {
                pin.data[i] = addr->data[5 - i];
            }
            havePin = YES;
        }
    } else {
        // Sync button bonding mode: host's Bluetooth address bytes in reverse order.
        NSString *hostAddr = [[IOBluetoothHostController defaultController] addressAsString];
        havePin = parseReversedAddressString(hostAddr, &pin);
    }
    if (havePin) {
        [pair replyPINCode:6 PINCode:&pin];
    } else {
        [pair stop];
        [self teardownAndNotify:NO];
    }
}

- (void)devicePairingFinished:(id)sender error:(IOReturn)error {
    (void)sender;
    self.pair = nil;
    if (self.closed) { return; }
    if (error == kIOReturnSuccess) {
        // Open control (0x11) then data (0x13) only after authentication completes.
        [self openControlChannel];
        return;
    }
    if (!self.triedHostPin) {
        // Retry once with host address PIN for red Sync-button pairing.
        self.triedHostPin = YES;
        self.pair = [IOBluetoothDevicePair pairWithDevice:self.device];
        self.pair.delegate = self;
        IOReturn retryErr = [self.pair start];
        if (retryErr == kIOReturnSuccess) {
            return;
        }
    }
    [self.manager enqueueLog:[NSString stringWithFormat:
        @"bluetooth: authentication failed for %@ (%d)", self.addressKey, (int)error]];
    [self teardownAndNotify:NO];
}

// IOBluetoothL2CAPChannelDelegate

- (void)l2capChannelOpenComplete:(IOBluetoothL2CAPChannel *)l2capChannel status:(IOReturn)error {
    if (self.closed) { return; }
    if (error != kIOReturnSuccess) {
        [self.manager enqueueLog:[NSString stringWithFormat:
            @"bluetooth: L2CAP PSM 0x%02x open failed for %@: %d",
            (unsigned)l2capChannel.PSM, self.addressKey, (int)error]];
        [self teardownAndNotify:self.ready];
        return;
    }
    if (l2capChannel.PSM == 0x0011) {
        self.controlChannel = l2capChannel;
        [self openDataChannel];
    } else if (l2capChannel.PSM == 0x0013) {
        self.dataChannel = l2capChannel;
        self.ready = YES;
        [self.manager connectionReady:self];
    }
}

- (void)l2capChannelData:(IOBluetoothL2CAPChannel *)l2capChannel
                    data:(void *)dataPointer
                  length:(size_t)dataLength {
    if (self.closed || !self.ready || l2capChannel != self.dataChannel || !dataPointer || dataLength == 0) {
        return;
    }
    NSData *payload = [NSData dataWithBytes:dataPointer length:dataLength];
    [self.manager enqueueEvent:ALCHEMII_BT_EVENT_REPORT connId:self.connId data:payload];
}

- (void)l2capChannelClosed:(IOBluetoothL2CAPChannel *)l2capChannel {
    (void)l2capChannel;
    [self teardownAndNotify:self.ready];
}

- (void)l2capChannelWriteComplete:(IOBluetoothL2CAPChannel *)l2capChannel
                           refcon:(void *)refcon
                           status:(IOReturn)error {
    (void)l2capChannel;
    (void)error;
    if (refcon) {
        free(refcon);
    }
}

@end

@implementation AlchemiiBluetooth

- (instancetype)init {
    self = [super init];
    if (self) {
        _byAddress = [NSMutableDictionary new];
        _byId = [NSMutableDictionary new];
        _events = [NSMutableArray new];
        _nextConnId = 1;
    }
    return self;
}

- (void)enqueueEvent:(int32_t)kind connId:(uint32_t)connId data:(NSData *)data {
    AlchemiiBtEvent *ev = [AlchemiiBtEvent new];
    ev.kind = kind;
    ev.connId = connId;
    ev.payload = data;
    @synchronized (self.events) {
        [self.events addObject:ev];
    }
}

- (void)enqueueLog:(NSString *)message {
    NSData *data = [message dataUsingEncoding:NSUTF8StringEncoding];
    [self enqueueEvent:ALCHEMII_BT_EVENT_LOG connId:0 data:data];
}

- (void)considerDevice:(IOBluetoothDevice *)device {
    if (self.stopped || !device) { return; }
    NSString *name = device.name;
    if (!isWiiRemoteName(name)) { return; }
    NSString *addr = device.addressString;
    if (!addr || self.byAddress[addr]) { return; }
    if (self.byAddress.count >= 4) { return; }

    AlchemiiBtConnection *conn = [AlchemiiBtConnection new];
    conn.manager = self;
    conn.device = device;
    conn.addressKey = addr;
    conn.deviceName = name;
    conn.connId = self.nextConnId++;
    self.byAddress[addr] = conn;
    @synchronized (self.byId) {
        self.byId[@(conn.connId)] = conn;
    }
    [conn start];
}

- (void)connectionReady:(AlchemiiBtConnection *)conn {
    NSMutableData *meta = [NSMutableData new];
    NSData *nameData = [conn.deviceName dataUsingEncoding:NSUTF8StringEncoding];
    NSData *addrData = [conn.addressKey dataUsingEncoding:NSUTF8StringEncoding];
    uint8_t nul = 0;
    [meta appendData:nameData];
    [meta appendBytes:&nul length:1];
    [meta appendData:addrData];
    [self enqueueEvent:ALCHEMII_BT_EVENT_CONNECTED connId:conn.connId data:meta];
}

- (void)connectionClosed:(AlchemiiBtConnection *)conn notifyRust:(BOOL)notify {
    if (conn.addressKey) {
        [self.byAddress removeObjectForKey:conn.addressKey];
    }
    @synchronized (self.byId) {
        [self.byId removeObjectForKey:@(conn.connId)];
    }
    if (notify) {
        [self enqueueEvent:ALCHEMII_BT_EVENT_DISCONNECTED connId:conn.connId data:nil];
    }
}

- (void)startInquiry {
    if (self.stopped) { return; }
    // Also attach already-paired Wii Remotes that are currently connected.
    for (IOBluetoothDevice *device in [IOBluetoothDevice pairedDevices]) {
        if (device.isConnected) {
            [self considerDevice:device];
        }
    }
    if (self.byAddress.count >= 4) {
        return;
    }
    if (!self.inquiry) {
        self.inquiry = [IOBluetoothDeviceInquiry inquiryWithDelegate:self];
        self.inquiry.inquiryLength = 8;
        self.inquiry.updateNewDeviceNames = YES;
    }
    [self.inquiry clearFoundDevices];
    IOReturn err = [self.inquiry start];
    if (err != kIOReturnSuccess && err != kIOReturnBusy) {
        [self enqueueLog:[NSString stringWithFormat:
            @"bluetooth: inquiry failed to start (%d); check macOS Bluetooth permission",
            (int)err]];
    }
}

// IOBluetoothDeviceInquiryDelegate

- (void)deviceInquiryDeviceFound:(IOBluetoothDeviceInquiry *)sender
                          device:(IOBluetoothDevice *)device {
    (void)sender;
    [self considerDevice:device];
}

- (void)deviceInquiryDeviceNameUpdated:(IOBluetoothDeviceInquiry *)sender
                                device:(IOBluetoothDevice *)device
                      devicesRemaining:(uint32_t)devicesRemaining {
    (void)sender;
    (void)devicesRemaining;
    [self considerDevice:device];
}

- (void)deviceInquiryComplete:(IOBluetoothDeviceInquiry *)sender
                        error:(IOReturn)error
                      aborted:(BOOL)aborted {
    (void)sender;
    (void)error;
    if (self.stopped || aborted) { return; }
    __weak AlchemiiBluetooth *weakSelf = self;
    dispatch_after(
        dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)),
        dispatch_get_main_queue(),
        ^{
            AlchemiiBluetooth *strongSelf = weakSelf;
            if (strongSelf && !strongSelf.stopped) {
                [strongSelf startInquiry];
            }
        }
    );
}

@end

void *alchemii_bt_start(void) {
    @autoreleasepool {
        AlchemiiBluetooth *bt = [AlchemiiBluetooth new];
        [bt startInquiry];
        return (__bridge_retained void *)bt;
    }
}

void alchemii_bt_stop(void *handle) {
    if (!handle) { return; }
    @autoreleasepool {
        AlchemiiBluetooth *bt = CFBridgingRelease(handle);
        bt.stopped = YES;
        [bt.inquiry stop];
        bt.inquiry.delegate = nil;
        bt.inquiry = nil;
        NSArray<AlchemiiBtConnection *> *conns;
        @synchronized (bt.byId) {
            conns = bt.byId.allValues;
        }
        for (AlchemiiBtConnection *conn in conns) {
            [conn teardownAndNotify:NO];
        }
    }
}

bool alchemii_bt_send(void *handle, uint32_t conn_id, const uint8_t *data, size_t len) {
    if (!handle || !data || len == 0 || len > UINT16_MAX) { return false; }
    @autoreleasepool {
        AlchemiiBluetooth *bt = (__bridge AlchemiiBluetooth *)handle;
        AlchemiiBtConnection *conn;
        @synchronized (bt.byId) {
            conn = bt.byId[@(conn_id)];
        }
        IOBluetoothL2CAPChannel *channel = conn.dataChannel;
        if (!channel || conn.closed) { return false; }
        void *copy = malloc(len);
        if (!copy) { return false; }
        memcpy(copy, data, len);
        IOReturn err = [channel writeAsync:copy length:(UInt16)len refcon:copy];
        if (err != kIOReturnSuccess) {
            free(copy);
            return false;
        }
        return true;
    }
}

int32_t alchemii_bt_poll(
    void *handle,
    uint32_t *conn_id,
    uint8_t *buf,
    size_t buf_len,
    size_t *out_len
) {
    if (!handle) { return ALCHEMII_BT_EVENT_NONE; }
    @autoreleasepool {
        AlchemiiBluetooth *bt = (__bridge AlchemiiBluetooth *)handle;
        AlchemiiBtEvent *ev = nil;
        @synchronized (bt.events) {
            if (bt.events.count > 0) {
                ev = bt.events[0];
                [bt.events removeObjectAtIndex:0];
            }
        }
        if (!ev) { return ALCHEMII_BT_EVENT_NONE; }
        *conn_id = ev.connId;
        size_t len = ev.payload.length;
        if (len > buf_len) { len = buf_len; }
        if (len > 0 && buf) {
            memcpy(buf, ev.payload.bytes, len);
        }
        *out_len = len;
        return ev.kind;
    }
}

// A running game is latency-critical whether or not its window is in front or it is making
// sound. Without this, App Nap throttles the process's timers once the window is covered and
// the game is paused (silent under the HOME screen), and the session loop and the window both
// stall (docs/rune-gui-rust.md, slice 4). Idle system sleep stays allowed.
void *alchemii_begin_game_activity(void) {
    id token = [[NSProcessInfo processInfo]
        beginActivityWithOptions:(NSActivityUserInitiatedAllowingIdleSystemSleep |
                                  NSActivityLatencyCritical)
                          reason:@"Running a game"];
    return (__bridge_retained void *)token;
}

void alchemii_end_game_activity(void *token) {
    if (token == NULL) {
        return;
    }
    id activity = (__bridge_transfer id)token;
    [[NSProcessInfo processInfo] endActivity:activity];
}
