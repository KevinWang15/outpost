#import <AVFoundation/AVFoundation.h>
#import <Speech/Speech.h>
#import <UIKit/UIKit.h>

typedef void (*SpeechCallback)(int64_t, const char *, NSString *);

@interface OutpostDictation : NSObject
@property(nonatomic) int64_t identifier;
@property(nonatomic) SpeechCallback event;
@property(nonatomic, strong) SFSpeechRecognizer *recognizer;
@property(nonatomic, strong) SFSpeechAudioBufferRecognitionRequest *request;
@property(nonatomic, strong) SFSpeechRecognitionTask *task;
@property(nonatomic, strong) AVAudioEngine *engine;
@property(nonatomic, copy) AVAudioSessionCategory previousCategory;
@property(nonatomic, copy) AVAudioSessionMode previousMode;
@property(nonatomic) AVAudioSessionCategoryOptions previousOptions;
- (void)authorize;
- (void)stopAudio;
- (void)end:(const char *)kind text:(NSString *)text;
@end

// Main thread only. Permission prompts and recognition callbacks can outlive
// the editor that started them, so each attempt has its own identity.
static OutpostDictation *current;

@implementation OutpostDictation
- (void)stopAudio {
    if (self.engine) {
        [self.engine.inputNode removeTapOnBus:0];
        [self.engine stop];
        self.engine = nil;
        [self.request endAudio];
    }
    if (self.previousCategory) {
        AVAudioSession *audio = AVAudioSession.sharedInstance;
        [audio setActive:NO withOptions:AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation error:NULL];
        [audio setCategory:self.previousCategory mode:self.previousMode options:self.previousOptions error:NULL];
        self.previousCategory = nil;
    }
}

- (void)end:(const char *)kind text:(NSString *)text {
    if (self != current) return;
    [NSNotificationCenter.defaultCenter removeObserver:self];
    [self stopAudio];
    if (self.task.state != SFSpeechRecognitionTaskStateCompleted) [self.task cancel];
    self.event(self.identifier, kind, text);
    current = nil;
}

- (void)interrupted:(NSNotification *)notification {
    if ([notification.name isEqualToString:AVAudioSessionInterruptionNotification] &&
        [notification.userInfo[AVAudioSessionInterruptionTypeKey] integerValue] != AVAudioSessionInterruptionTypeBegan) return;
    [self end:"cancelled" text:nil];
}

- (void)listen {
    AVAudioSession *audio = AVAudioSession.sharedInstance;
    self.previousCategory = audio.category;
    self.previousMode = audio.mode;
    self.previousOptions = audio.categoryOptions;
    NSError *error = nil;
    if (![audio setCategory:AVAudioSessionCategoryRecord mode:AVAudioSessionModeMeasurement options:0 error:&error] ||
        ![audio setActive:YES error:&error]) {
        [self end:"error" text:@"Microphone unavailable. Try again."];
        return;
    }
    AVAudioEngine *engine = [AVAudioEngine new];
    AVAudioInputNode *input = engine.inputNode;
    AVAudioFormat *format = [input outputFormatForBus:0];
    if (!format.channelCount || !format.sampleRate) {
        [self end:"error" text:@"No microphone available."];
        return;
    }
    SFSpeechAudioBufferRecognitionRequest *request = [SFSpeechAudioBufferRecognitionRequest new];
    request.requiresOnDeviceRecognition = YES;
    request.shouldReportPartialResults = YES;
    request.taskHint = SFSpeechRecognitionTaskHintDictation;
    self.request = request;
    self.engine = engine;
    [input installTapOnBus:0 bufferSize:1024 format:format block:^(AVAudioPCMBuffer *buffer, AVAudioTime *time) {
        [request appendAudioPCMBuffer:buffer];
    }];
    __weak OutpostDictation *attempt = self;
    self.task = [self.recognizer recognitionTaskWithRequest:request
        resultHandler:^(SFSpeechRecognitionResult *result, NSError *failure) {
            dispatch_async(dispatch_get_main_queue(), ^{
                OutpostDictation *owner = attempt;
                if (!owner || owner != current) return;
                NSString *text = result.bestTranscription.formattedString;
                if (result.isFinal) [owner end:"final" text:text];
                else if (failure) [owner end:"error" text:@"Couldn’t recognize speech on this device. Try again."];
                else if (text.length) owner.event(owner.identifier, "partial", text);
            });
        }];
    [engine prepare];
    if (![engine startAndReturnError:&error]) {
        [self end:"error" text:@"Couldn’t start the microphone. Try again."];
        return;
    }
    self.event(self.identifier, "listening", nil);
}

- (void)authorize {
    if (!self.recognizer.supportsOnDeviceRecognition) {
        [self end:"error" text:@"On-device speech is unavailable for this language. Change the dictation language in Terminal preferences."];
        return;
    }
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center addObserver:self selector:@selector(interrupted:) name:UIApplicationDidEnterBackgroundNotification object:nil];
    [center addObserver:self selector:@selector(interrupted:) name:AVAudioSessionInterruptionNotification object:nil];
    __weak OutpostDictation *attempt = self;
    [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus status) {
        dispatch_async(dispatch_get_main_queue(), ^{
            OutpostDictation *owner = attempt;
            if (!owner || owner != current) return;
            if (status != SFSpeechRecognizerAuthorizationStatusAuthorized) {
                [owner end:"error" text:@"Allow Speech Recognition for Outpost in Settings to dictate."];
                return;
            }
            [AVAudioSession.sharedInstance requestRecordPermission:^(BOOL allowed) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    OutpostDictation *target = attempt;
                    if (!target || target != current) return;
                    if (allowed) [target listen];
                    else [target end:"error" text:@"Allow microphone access for Outpost in Settings to dictate."];
                });
            }];
        });
    }];
}
@end

void outpost_dictate(int64_t identifier, NSString *language, SpeechCallback event) {
    [current end:"cancelled" text:nil];
    current = [OutpostDictation new];
    current.identifier = identifier;
    current.event = event;
    current.recognizer = language.length
        ? [[SFSpeechRecognizer alloc] initWithLocale:[NSLocale localeWithLocaleIdentifier:language]]
        : [SFSpeechRecognizer new];
    [current authorize];
}

void outpost_dictate_finish(int64_t identifier) {
    if (current.identifier == identifier) [current stopAudio];
}

void outpost_dictate_cancel(int64_t identifier) {
    if (current.identifier == identifier) [current end:"cancelled" text:nil];
}
