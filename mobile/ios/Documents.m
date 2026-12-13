// GPUI's iOS backend has no document dialogs or binary clipboard. Confine
// UIKit to this bridge. The Rust caller owns the staging directory.
#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <objc/runtime.h>

typedef void (*Reply)(void *, const char *, const char *);
@interface OutpostDocuments : NSObject <UIDocumentPickerDelegate>
@property(nonatomic,copy) void (^reply)(NSString *,NSString *);
@property(nonatomic,copy) NSString *path;
@property(nonatomic) BOOL exporting;
@end

@implementation OutpostDocuments
- (void)finish:(NSString *)name error:(NSString *)error {
    if (self.reply) self.reply(name,error);
    self.reply = nil;
}
- (void)dealloc {
    if (_reply) _reply(nil,nil);
}
- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    [self finish:nil error:nil];
}
- (void)documentPicker:(UIDocumentPickerViewController *)controller didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    NSURL *url = urls.firstObject;
    if (!url || self.exporting) {
        [self finish:url.lastPathComponent error:nil];
        return;
    }
    // asCopy gives us a local file. Move only that temporary copy.
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
        NSString *name = url.lastPathComponent;
        NSURL *to = [NSURL fileURLWithPath:[self.path stringByAppendingPathComponent:name]];
        NSError *error = nil;
        BOOL ok = [[NSFileManager defaultManager] moveItemAtURL:url toURL:to error:&error];
        [self finish:ok ? name : nil error:error.localizedDescription];
    });
}
@end

void outpost_document(int operation,const char *path,void *context,Reply reply) {
    OutpostDocuments *bridge = [OutpostDocuments new];
    bridge.path = [NSString stringWithUTF8String:path];
    bridge.reply = ^(NSString *name,NSString *error) {
        reply(context,name.UTF8String,error.UTF8String);
    };
    if (operation == 2) {
        UIPasteboard *board = UIPasteboard.generalPasteboard;
        NSData *data = [board dataForPasteboardType:UTTypePNG.identifier]
            ?: [board dataForPasteboardType:UTTypeJPEG.identifier]
            ?: [board dataForPasteboardType:UTTypeGIF.identifier]
            ?: [board dataForPasteboardType:UTTypeWebP.identifier];
        UIImage *image = data ? nil : board.image;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            NSData *bytes = data ?: (image ? UIImagePNGRepresentation(image) : nil);
            if (!bytes || bytes.length > 128 * 1024 * 1024) {
                [bridge finish:nil error:@"Copy an image up to 128 MiB first."];
                return;
            }
            NSString *name = @"clipboard";
            BOOL ok = [bytes writeToFile:[bridge.path stringByAppendingPathComponent:name] atomically:YES];
            [bridge finish:ok ? name : nil error:ok ? nil : @"Couldn’t read the clipboard image."];
        });
        return;
    }
    UIViewController *root = nil;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if ([scene isKindOfClass:UIWindowScene.class] && scene.activationState == UISceneActivationStateForegroundActive) {
            root = ((UIWindowScene *)scene).keyWindow.rootViewController;
            if (root) break;
        }
    }
    if (!root || root.presentedViewController) {
        [bridge finish:nil error:@"Close the open sheet and try again."];
        return;
    }
    bridge.exporting = operation == 1;
    UIDocumentPickerViewController *picker = bridge.exporting
        ? [[UIDocumentPickerViewController alloc] initForExportingURLs:@[[NSURL fileURLWithPath:bridge.path]] asCopy:YES]
        : [[UIDocumentPickerViewController alloc] initForOpeningContentTypes:@[UTTypeData] asCopy:YES];
    picker.delegate = bridge;
    objc_setAssociatedObject(picker,@selector(documentPickerWasCancelled:),bridge,OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [root presentViewController:picker animated:YES completion:nil];
}
