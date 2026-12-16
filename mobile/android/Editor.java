package dev.gpui.mobile;

import android.app.Dialog;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.GradientDrawable;
import android.text.InputType;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowManager.LayoutParams;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;

/** One real EditText owns gestures, selection, paste and the input connection.
 * GPUI runs on another thread and reads only immutable snapshots. */
final class Editor {
    // EditorKind in mobile/src/ui/editor.rs
    private static final int DRAFT = 0, ADDRESS = 1, SEARCH = 2, FIND = 3, SECRET = 5, MULTILINE = 6;
    private final GpuiActivity activity;
    private Dialog panel;
    private EditText field;
    private ImageButton clear;
    private boolean active;
    private int mounted;
    private volatile int requested;
    private volatile Snapshot snapshot;
    private static native void changed();

    static final class Snapshot {
        final String text;
        final int lines;
        final boolean marked, focused, submitted;

        Snapshot(Snapshot consumed) {
            text = consumed.text;
            lines = consumed.lines;
            marked = consumed.marked;
            focused = consumed.focused;
            submitted = false;
        }

        Snapshot(EditText view, boolean focused, boolean submitted) {
            text = view.getText().toString();
            lines = view.getLineCount();
            marked = composing(view);
            this.focused = focused;
            this.submitted = submitted;
        }
    }

    Editor(GpuiActivity activity) {
        this.activity = activity;
    }

    private static boolean composing(EditText view) {
        return BaseInputConnection.getComposingSpanStart(view.getText()) >= 0;
    }

    synchronized Snapshot read() {
        Snapshot current = snapshot;
        if (current != null && current.submitted) {
            // The GPUI thread consumes the Return together with its text.
            snapshot = new Snapshot(current);
        }
        return current;
    }

    private synchronized void publish(boolean submit) {
        if (field == null || mounted != requested) return;
        snapshot = new Snapshot(field, active, submit || (snapshot != null && snapshot.submitted));
        if (clear != null) clear.setVisibility(snapshot.text.isEmpty() ? View.GONE : View.VISIBLE);
        changed();
    }

    private synchronized void edited(EditText input) {
        // Only mounting or completing an insert makes a null snapshot readable.
        if (input == field && snapshot != null) publish(false);
    }

    private int px(float dp) {
        return Math.round(dp * activity.getResources().getDisplayMetrics().density);
    }

    private InputMethodManager keyboard() {
        return activity.getSystemService(InputMethodManager.class);
    }

    private void focus(boolean focused) {
        if (active == focused) return;
        active = focused;
        if (active) {
            panel.getWindow().clearFlags(LayoutParams.FLAG_NOT_FOCUSABLE);
            field.requestFocus();
            if (field.hasWindowFocus()) keyboard().showSoftInput(field, 0);
        } else {
            keyboard().hideSoftInputFromWindow(field.getWindowToken(), 0);
            field.clearFocus();
            panel.getWindow().addFlags(LayoutParams.FLAG_NOT_FOCUSABLE);
        }
        field.setCursorVisible(active);
        ((GradientDrawable) field.getBackground()).setStroke(px(1), active ? 0xffa3a3a3 : 0xff303030);
        publish(false);
    }

    private EditText input(String initial, String hint, int kind) {
        EditText view = new EditText(activity) {
            @Override public boolean onTouchEvent(MotionEvent event) {
                if (event.getActionMasked() == MotionEvent.ACTION_DOWN && this == field) focus(true);
                return super.onTouchEvent(event);
            }
            @Override public void onWindowFocusChanged(boolean focused) {
                super.onWindowFocusChanged(focused);
                if (focused && this == field && active) keyboard().showSoftInput(this, 0);
            }
            @Override protected void onTextChanged(CharSequence text, int start, int before, int after) {
                super.onTextChanged(text, start, before, after);
                edited(this);
            }
            @Override protected void onDraw(Canvas canvas) {
                super.onDraw(canvas);
                // Word wrapping and composition can change without a text edit.
                Snapshot last = snapshot;
                if (last != null && (last.lines != getLineCount() || last.marked != composing(this))) {
                    edited(this);
                }
            }
        };
        boolean search = kind == SEARCH || kind == FIND;
        boolean multiline = kind == DRAFT || kind == MULTILINE;
        view.setHint(hint);
        view.setTextColor(0xffebebeb);
        view.setHintTextColor(0xff949494);
        view.setTextSize(search ? 15 : 16);
        view.setGravity(Gravity.START | (kind == MULTILINE ? Gravity.TOP : Gravity.CENTER_VERTICAL));
        GradientDrawable background = new GradientDrawable();
        background.setColor(0xff191919);
        background.setCornerRadius(px(kind == DRAFT ? 15 : 13));
        background.setStroke(px(1), 0xff303030);
        view.setBackground(background);
        view.setPadding(px(14), px(kind == MULTILINE ? 10 : 6), px(search ? 44 : 14), px(6));
        if (search) {
            var icon = activity.getDrawable(android.R.drawable.ic_menu_search).mutate();
            icon.setTint(0xffa3a3a3);
            icon.setBounds(0, 0, px(22), px(22));
            view.setCompoundDrawablesRelative(icon, null, null, null);
            view.setCompoundDrawablePadding(px(8));
        }
        view.setSingleLine(!multiline);
        int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        if (multiline) type |= InputType.TYPE_TEXT_FLAG_MULTI_LINE;
        if (kind == SECRET) type |= InputType.TYPE_TEXT_VARIATION_PASSWORD;
        if (kind == ADDRESS) type |= InputType.TYPE_TEXT_VARIATION_URI;
        view.setInputType(type);
        int action = multiline ? EditorInfo.IME_ACTION_NONE : search ? EditorInfo.IME_ACTION_SEARCH
                : kind == ADDRESS ? EditorInfo.IME_ACTION_GO : EditorInfo.IME_ACTION_DONE;
        view.setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | action);
        if (!multiline) {
            view.setFilters(new android.text.InputFilter[]{(source, start, end, dest, a, b) -> {
                for (int i = start; i < end; i++) {
                    char c = source.charAt(i);
                    if (c == '\n' || c == '\r') return dest.subSequence(a, b);
                }
                return null;
            }});
            view.setOnEditorActionListener((v, id, event) -> {
                if (v == field && !composing(field)
                        && (event == null || event.getAction() == KeyEvent.ACTION_DOWN)) publish(true);
                return true;
            });
        }
        view.setCursorVisible(false);
        view.setText(initial);
        view.setSelection(view.length());
        return view;
    }

    // NativeActivity owns the main window's surface and input queue. A small
    // non-modal window gives EditText a DecorView for the system edit menu.
    // Until tapped, a visible search field must leave focus with the Activity.
    private void mount(String initial, String hint, int kind) {
        panel = new Dialog(activity, android.R.style.Theme_Material_Dialog_NoActionBar);
        panel.setCancelable(false);
        Window window = panel.getWindow();
        window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        window.clearFlags(LayoutParams.FLAG_DIM_BEHIND);
        window.addFlags(LayoutParams.FLAG_NOT_TOUCH_MODAL | LayoutParams.FLAG_LAYOUT_IN_SCREEN
                | LayoutParams.FLAG_NOT_FOCUSABLE);
        window.setSoftInputMode(LayoutParams.SOFT_INPUT_ADJUST_NOTHING);
        window.setWindowAnimations(0);
        FrameLayout container = new FrameLayout(activity);
        field = input(initial, hint, kind);
        container.addView(field);
        if (kind == SEARCH || kind == FIND) {
            clear = new ImageButton(activity);
            clear.setBackgroundColor(Color.TRANSPARENT);
            clear.setImageResource(android.R.drawable.ic_menu_close_clear_cancel);
            clear.setPadding(px(11), px(11), px(11), px(11));
            clear.setColorFilter(0xffa3a3a3);
            clear.setContentDescription("Clear search");
            clear.setOnClickListener(v -> field.getText().clear());
            container.addView(clear, new FrameLayout.LayoutParams(px(44), px(44), Gravity.END | Gravity.CENTER_VERTICAL));
        }
        panel.setContentView(container);
    }

    private synchronized int invalidate() {
        snapshot = null;
        return ++requested;
    }

    void layout(float x, float y, float width, float height,
                float clipX, float clipY, float clipWidth, float clipHeight,
                String initial, String hint, int kind, boolean focused) {
        final int next = initial == null ? requested : invalidate();
        activity.runOnUiThread(() -> {
            if (activity.isDestroyed() || next != requested) return;
            if (initial != null) {
                dismiss();
                mount(initial, hint, kind);
                mounted = next;
            }
            if (panel == null) return;
            int[] surface = new int[2];
            activity.gpuiA11yHost().getLocationInWindow(surface);
            Window window = panel.getWindow();
            LayoutParams frame = window.getAttributes();
            if (android.os.Build.VERSION.SDK_INT >= 30) frame.setFitInsetsTypes(0);
            frame.gravity = Gravity.TOP | Gravity.LEFT;
            // A zero-size Dialog may expand to its content. Keep an offscreen
            // editor alive for the IME without drawing or intercepting taps.
            boolean hidden = clipWidth <= 0 || clipHeight <= 0;
            frame.width = Math.max(1, px(clipWidth));
            frame.height = Math.max(1, px(clipHeight));
            frame.alpha = hidden ? 0 : 1;
            if (hidden) frame.flags |= LayoutParams.FLAG_NOT_TOUCHABLE;
            else frame.flags &= ~LayoutParams.FLAG_NOT_TOUCHABLE;
            frame.x = px(clipX) + surface[0];
            frame.y = px(clipY) + surface[1];
            window.setAttributes(frame);
            FrameLayout.LayoutParams row = new FrameLayout.LayoutParams(px(width), px(height));
            row.leftMargin = px(x - clipX);
            row.topMargin = px(y - clipY);
            field.setLayoutParams(row);
            if (initial != null) {
                panel.show();
                window.setLayout(frame.width, frame.height);
                if (!focused) publish(false);
            }
            focus(focused);
        });
    }

    boolean showing() {
        return active;
    }

    void paste() {
        int session = requested;
        activity.runOnUiThread(() -> {
            if (field != null && session == mounted && session == requested)
                field.onTextContextMenuItem(android.R.id.pasteAsPlainText);
        });
    }

    synchronized void insert(String text) {
        int session = requested;
        // Until the UI thread commits this edit, Send must not see the old draft.
        snapshot = null;
        activity.runOnUiThread(() -> {
            if (field == null || session != mounted || session != requested) return;
            var editable = field.getText();
            int start = Math.min(field.getSelectionStart(), field.getSelectionEnd());
            int end = Math.max(field.getSelectionStart(), field.getSelectionEnd());
            if (start >= 0 && !composing(field)) {
                field.beginBatchEdit();
                editable.replace(start, end, text);
                field.setSelection(start + text.length());
                field.endBatchEdit();
            }
            publish(false);
        });
    }

    private void dismiss() {
        if (panel == null) return;
        if (active) keyboard().hideSoftInputFromWindow(field.getWindowToken(), 0);
        active = false;
        field = null;
        clear = null;
        panel.dismiss();
        panel = null;
    }

    void hide() {
        invalidate();
        activity.runOnUiThread(this::dismiss);
    }
}
