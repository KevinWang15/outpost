#import <UIKit/UIKit.h>

// The app has a single GPUI surface. All calls, including reads, are on
// UIKit's main thread. The system owns the text interaction and edit menu.
@interface OutpostComposer : UITextView <UITextViewDelegate>
@property(nonatomic, strong) UILabel *hint;
@property(nonatomic) void (*changed)(void);
@end

@implementation OutpostComposer
- (void)textViewDidChange:(UITextView *)view {
    self.hint.hidden = self.hasText;
    self.changed();
}
- (void)textViewDidChangeSelection:(UITextView *)view {
    // A candidate can be committed without changing the string.
    self.changed();
}
@end

static OutpostComposer *editor;

void outpost_editor_hide(void) {
    editor.delegate = nil;
    [editor resignFirstResponder];
    [editor removeFromSuperview];
    editor = nil;
}

void outpost_editor_layout(float x, float y, float width, float height,
                           NSString *initial, NSString *placeholder, void (*changed)(void)) {
    CGRect frame = CGRectMake(x, y, width, height);
    if (!initial) {
        BOOL rewrap = editor.bounds.size.width != width;
        editor.frame = frame;
        if (rewrap) changed();
        return;
    }
    outpost_editor_hide();
    UIWindow *window = nil;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if ([scene isKindOfClass:UIWindowScene.class] && (window = ((UIWindowScene *)scene).keyWindow)) break;
    }
    if (!window) return;
    editor = [[OutpostComposer alloc] initWithFrame:frame];
    editor.changed = changed;
    editor.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
    editor.font = [UIFont systemFontOfSize:16];
    editor.backgroundColor = [UIColor colorWithWhite:0.10 alpha:1];
    editor.textColor = [UIColor colorWithWhite:0.92 alpha:1];
    editor.tintColor = UIColor.whiteColor;
    editor.layer.cornerRadius = 15;
    editor.layer.borderColor = [UIColor colorWithWhite:0.19 alpha:1].CGColor;
    editor.layer.borderWidth = 1;
    editor.autocorrectionType = UITextAutocorrectionTypeNo;
    editor.autocapitalizationType = UITextAutocapitalizationTypeNone;
    editor.smartQuotesType = UITextSmartQuotesTypeNo;
    editor.smartDashesType = UITextSmartDashesTypeNo;
    editor.smartInsertDeleteType = UITextSmartInsertDeleteTypeNo;
    editor.contentInsetAdjustmentBehavior = UIScrollViewContentInsetAdjustmentNever;
    editor.textContainer.lineFragmentPadding = 0;
    CGFloat padding = floor((height - editor.font.lineHeight) / 2);
    editor.textContainerInset = UIEdgeInsetsMake(padding, 12, padding, 12);
    editor.text = initial;
    editor.selectedRange = NSMakeRange(initial.length, 0);
    editor.accessibilityLabel = placeholder;
    editor.hint = [[UILabel alloc] initWithFrame:CGRectMake(12, padding, MAX(0, width-24), editor.font.lineHeight)];
    editor.hint.autoresizingMask = UIViewAutoresizingFlexibleWidth;
    editor.hint.font = editor.font;
    editor.hint.text = placeholder;
    editor.hint.textColor = [UIColor colorWithWhite:0.58 alpha:1];
    editor.hint.hidden = editor.hasText;
    editor.hint.isAccessibilityElement = NO;
    [editor addSubview:editor.hint];
    editor.delegate = editor;
    [window addSubview:editor];
    [editor becomeFirstResponder];
    changed();
}

NSString *outpost_editor_read(bool *marked, size_t *lines) {
    if (!editor) return nil;
    *marked = editor.markedTextRange != nil;
    UIEdgeInsets edges = editor.textContainerInset;
    CGFloat height = [editor sizeThatFits:CGSizeMake(editor.bounds.size.width, CGFLOAT_MAX)].height;
    *lines = MAX(1, round((height - edges.top - edges.bottom) / editor.font.lineHeight));
    return editor.text;
}

void outpost_editor_insert(NSString *text) {
    if (editor && !editor.markedTextRange) [editor insertText:text];
}

void outpost_editor_paste(void) {
    [editor paste:nil];
}
