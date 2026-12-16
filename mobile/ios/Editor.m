#import <UIKit/UIKit.h>

// Values match EditorKind in the shared phone UI.
typedef NS_ENUM(int32_t, EditorKind) {
    Draft, Address, Search, Find, Text, Secret, Multiline
};

static UIColor *gray(CGFloat white) {
    return [UIColor colorWithWhite:white alpha:1];
}

// The container clips the native view to its scrolling GPUI row. UIKit owns
// the field, its input session, gestures, undo manager and edit menu.
@interface OutpostEditor : UIView <UITextFieldDelegate, UITextViewDelegate>
@property(nonatomic, strong) UITextField *line;
@property(nonatomic, strong) UITextView *area;
@property(nonatomic, strong) UILabel *hint;
@property(nonatomic) void (*changed)(void);
@property(nonatomic) BOOL submitted;
@property(nonatomic) BOOL draft;
@property(nonatomic, readonly) UIView *control;
@end

@implementation OutpostEditor
- (UIView *)control { return self.line ? (UIView *)self.line : self.area; }

- (void)edited {
    self.hint.hidden = self.area.hasText;
    self.control.layer.borderColor = gray(self.control.isFirstResponder && !self.draft ? 0.64 : 0.19).CGColor;
    self.changed();
}

- (BOOL)textFieldShouldReturn:(UITextField *)field {
    if (!field.markedTextRange) {
        self.submitted = YES;
        self.changed();
    }
    return NO;
}

- (BOOL)textField:(UITextField *)field shouldChangeCharactersInRange:(NSRange)range
replacementString:(NSString *)text {
    // In particular a paste cannot act as a Return on the sign-in screen.
    return [text rangeOfCharacterFromSet:NSCharacterSet.newlineCharacterSet].location == NSNotFound;
}

- (void)textFieldDidChangeSelection:(UITextField *)field { [self edited]; }
- (void)textViewDidChange:(UITextView *)view { [self edited]; }
- (void)textViewDidChangeSelection:(UITextView *)view { [self edited]; }
- (void)textViewDidBeginEditing:(UITextView *)view { [self edited]; }
- (void)textViewDidEndEditing:(UITextView *)view { [self edited]; }

- (void)install:(EditorKind)kind text:(NSString *)text hint:(NSString *)placeholder
          size:(CGSize)size {
    self.clipsToBounds = YES;
    self.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
    self.draft = kind == Draft;
    CGRect frame = (CGRect){CGPointZero, size};
    BOOL search = kind == Search || kind == Find;
    UIFont *font = [UIFont systemFontOfSize:search ? 15 : 16];

    if (self.draft || kind == Multiline) {
        UITextView *area = [[UITextView alloc] initWithFrame:frame];
        self.area = area;
        area.font = font;
        area.textColor = gray(0.92);
        area.contentInsetAdjustmentBehavior = UIScrollViewContentInsetAdjustmentNever;
        area.textContainer.lineFragmentPadding = 0;
        CGFloat pad = self.draft ? floor((size.height - font.lineHeight) / 2) : 12;
        area.textContainerInset = UIEdgeInsetsMake(pad, 12, pad, 12);
        area.text = text;
        area.selectedRange = NSMakeRange(text.length, 0);
        self.hint = [[UILabel alloc] initWithFrame:CGRectMake(12, pad, MAX(0, size.width - 24), font.lineHeight)];
        self.hint.autoresizingMask = UIViewAutoresizingFlexibleWidth;
        self.hint.font = font;
        self.hint.text = placeholder;
        self.hint.textColor = gray(0.58);
        self.hint.hidden = area.hasText;
        self.hint.isAccessibilityElement = NO;
        [area addSubview:self.hint];
        area.delegate = self;
    } else {
        UITextField *line = [[UITextField alloc] initWithFrame:frame];
        self.line = line;
        line.font = font;
        line.textColor = gray(0.92);
        line.secureTextEntry = kind == Secret;
        line.keyboardType = kind == Address ? UIKeyboardTypeURL : UIKeyboardTypeDefault;
        line.returnKeyType = search ? UIReturnKeySearch : kind == Address ? UIReturnKeyGo : UIReturnKeyDone;
        line.attributedPlaceholder = [[NSAttributedString alloc] initWithString:placeholder
            attributes:@{NSForegroundColorAttributeName:gray(0.58)}];
        line.leftView = [[UIView alloc] initWithFrame:CGRectMake(0, 0, search ? 43 : 14, size.height)];
        line.leftViewMode = UITextFieldViewModeAlways;
        if (search) {
            UIImageView *icon = [[UIImageView alloc] initWithImage:[UIImage systemImageNamed:@"magnifyingglass"]];
            icon.frame = CGRectMake(15, (size.height - 19) / 2, 19, 19);
            icon.contentMode = UIViewContentModeScaleAspectFit;
            icon.tintColor = gray(0.64);
            [line.leftView addSubview:icon];
        }
        line.clearButtonMode = UITextFieldViewModeAlways;
        line.text = text;
        line.delegate = self;
        [line addTarget:self action:@selector(edited) forControlEvents:UIControlEventAllEditingEvents];
    }
    id<UITextInputTraits> traits = self.line ? (id)self.line : self.area;
    traits.autocorrectionType = UITextAutocorrectionTypeNo;
    traits.spellCheckingType = UITextSpellCheckingTypeNo;
    traits.autocapitalizationType = UITextAutocapitalizationTypeNone;
    traits.smartQuotesType = UITextSmartQuotesTypeNo;
    traits.smartDashesType = UITextSmartDashesTypeNo;
    traits.smartInsertDeleteType = UITextSmartInsertDeleteTypeNo;
    traits.keyboardAppearance = UIKeyboardAppearanceDark;
    UIView *control = self.control;
    control.tintColor = UIColor.whiteColor;
    control.accessibilityLabel = placeholder;
    control.backgroundColor = gray(0.10);
    control.layer.cornerRadius = self.draft ? 15 : 13;
    control.layer.borderColor = gray(0.19).CGColor;
    control.layer.borderWidth = 1;
    [self addSubview:control];
}
@end

static OutpostEditor *editor;

void outpost_editor_hide(void) {
    editor.line.delegate = nil;
    editor.area.delegate = nil;
    [editor.line removeTarget:editor action:NULL forControlEvents:UIControlEventAllEvents];
    [editor.control resignFirstResponder];
    [editor removeFromSuperview];
    editor = nil;
}

void outpost_editor_layout(float x, float y, float width, float height,
                           float clipX, float clipY, float clipWidth, float clipHeight,
                           NSString *initial, NSString *placeholder, int32_t kind,
                           bool focused, void (*changed)(void)) {
    if (initial) {
        outpost_editor_hide();
        UIWindow *window = nil;
        for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
            if ([scene isKindOfClass:UIWindowScene.class] && (window = ((UIWindowScene *)scene).keyWindow)) break;
        }
        if (!window) return;
        editor = [[OutpostEditor alloc] init];
        editor.changed = changed;
        [editor install:kind text:initial hint:placeholder size:CGSizeMake(width, height)];
        [window addSubview:editor];
    }
    BOOL rewrap = editor.control.bounds.size.width != width;
    editor.frame = CGRectMake(clipX, clipY, clipWidth, clipHeight);
    editor.control.frame = CGRectMake(x - clipX, y - clipY, width, height);
    if (focused && !editor.control.isFirstResponder) [editor.control becomeFirstResponder];
    if (!focused && editor.control.isFirstResponder) [editor.control resignFirstResponder];
    if (initial || rewrap) [editor edited];
}

NSString *outpost_editor_read(bool *marked, size_t *lines, bool *focused, bool *submitted) {
    if (!editor) return nil;
    *focused = editor.control.isFirstResponder;
    *submitted = editor.submitted;
    editor.submitted = NO;
    *marked = editor.line.markedTextRange != nil || editor.area.markedTextRange != nil;
    *lines = 1;
    if (editor.draft) {
        UITextView *area = editor.area;
        UIEdgeInsets edges = area.textContainerInset;
        CGFloat height = [area sizeThatFits:CGSizeMake(area.bounds.size.width, CGFLOAT_MAX)].height;
        *lines = MAX(1, round((height - edges.top - edges.bottom) / area.font.lineHeight));
    }
    return editor.line ? editor.line.text : editor.area.text;
}

void outpost_editor_insert(NSString *text) {
    if (editor.draft && !editor.area.markedTextRange) [editor.area insertText:text];
}

void outpost_editor_paste(void) {
    if (editor.draft) [editor.area paste:nil];
}
