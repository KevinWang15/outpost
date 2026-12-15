package dev.gpui.mobile;

import android.app.Dialog;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.GradientDrawable;
import android.text.InputType;
import android.view.Gravity;
import android.view.Window;
import android.view.WindowManager.LayoutParams;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

/** EditText owns selection handles, the edit menu and the input connection.
 * GPUI runs on another thread and only reads immutable snapshots. */
final class Composer {
    private final GpuiActivity activity;
    private EditText field;
    private Dialog panel;
    private static native void changed();

    static final class Draft {
        final String text;
        final int lines;
        final boolean marked;

        Draft(EditText view) {
            text = view.getText().toString();
            lines = view.getLineCount();
            marked = BaseInputConnection.getComposingSpanStart(view.getText()) >= 0;
        }
    }

    private volatile Draft draft;
    private volatile int requested;
    private int mounted;

    Composer(GpuiActivity activity) {
        this.activity = activity;
    }

    private synchronized void publish() {
        if (field == null || mounted != requested) return;
        draft = new Draft(field);
        changed();
    }

    private synchronized void edited(EditText input) {
        // Only mounting the field or completing an insert can make a null
        // snapshot readable again. IME callbacks may run before either one.
        if (input == field && draft != null) publish();
    }

    private int px(float dp) {
        return Math.round(dp * activity.getResources().getDisplayMetrics().density);
    }

    void layout(float x, float y, float width, float height, String initial, String hint) {
        // Invalidate the last view synchronously, before the UI thread mounts
        // a new session. Never report a previous draft to the GPUI thread.
        final int next;
        synchronized (this) {
            if (initial != null) {
                requested++;
                draft = null;
            }
            next = requested;
        }
        activity.runOnUiThread(() -> {
            if (activity.isDestroyed() || next != requested) return;
            // NativeActivity owns the main window's surface and input queue.
            // A small, non-modal Dialog gives EditText its own surface and a
            // DecorView for selection handles and the floating edit menu.
            if (initial != null) {
                panel = new Dialog(activity, android.R.style.Theme_Material_Dialog_NoActionBar);
                panel.setCancelable(false);
                Window window = panel.getWindow();
                window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
                window.clearFlags(LayoutParams.FLAG_DIM_BEHIND);
                window.addFlags(LayoutParams.FLAG_NOT_TOUCH_MODAL | LayoutParams.FLAG_LAYOUT_IN_SCREEN);
                window.setSoftInputMode(LayoutParams.SOFT_INPUT_ADJUST_NOTHING);
                window.setWindowAnimations(0);
            }
            if (panel == null) return;
            int[] surface = new int[2];
            activity.gpuiA11yHost().getLocationInWindow(surface);
            LayoutParams frame = panel.getWindow().getAttributes();
            if (android.os.Build.VERSION.SDK_INT >= 30) frame.setFitInsetsTypes(0);
            frame.gravity = Gravity.TOP | Gravity.LEFT;
            frame.width = px(width);
            frame.height = px(height);
            frame.x = px(x) + surface[0];
            frame.y = px(y) + surface[1];
            panel.getWindow().setAttributes(frame);
            if (initial == null) return;
            EditText input = new EditText(activity) {
                @Override public void onWindowFocusChanged(boolean focused) {
                    super.onWindowFocusChanged(focused);
                    if (focused && field == this) {
                        activity.getSystemService(InputMethodManager.class).showSoftInput(this, 0);
                    }
                }
                @Override protected void onTextChanged(CharSequence text, int start, int before, int after) {
                    super.onTextChanged(text, start, before, after);
                    edited(this);
                }
                @Override protected void onSelectionChanged(int start, int end) {
                    super.onSelectionChanged(start, end);
                    edited(this);
                }
                @Override protected void onDraw(Canvas canvas) {
                    super.onDraw(canvas);
                    // Word wrapping and IME spans can change without a text edit.
                    Draft snapshot = draft;
                    if (snapshot != null && (snapshot.lines != getLineCount()
                            || snapshot.marked != (BaseInputConnection.getComposingSpanStart(getText()) >= 0))) {
                        edited(this);
                    }
                }
            };
            input.setHint(hint);
            input.setTextColor(0xffebebeb);
            input.setHintTextColor(0xff949494);
            input.setTextSize(16);
            input.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
            input.setPadding(px(12), px(6), px(12), px(6));
            GradientDrawable background = new GradientDrawable();
            background.setColor(0xff191919);
            background.setCornerRadius(px(15));
            background.setStroke(px(1), 0xff303030);
            input.setBackground(background);
            input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
            input.setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI);
            input.setText(initial);
            input.setSelection(initial.length());
            mounted = next;
            field = input;
            panel.setContentView(field);
            panel.show();
            panel.getWindow().setLayout(px(width), px(height));
            field.requestFocus();
            publish();
        });
    }

    boolean showing() {
        return field != null;
    }

    void paste() {
        activity.runOnUiThread(() -> {
            if (field != null) field.onTextContextMenuItem(android.R.id.pasteAsPlainText);
        });
    }

    synchronized void insert(String text) {
        int session = requested;
        // Until the UI thread commits this edit, Send must not see the old draft.
        draft = null;
        activity.runOnUiThread(() -> {
            if (field == null || session != mounted || session != requested) return;
            var editable = field.getText();
            int start = Math.min(field.getSelectionStart(), field.getSelectionEnd());
            int end = Math.max(field.getSelectionStart(), field.getSelectionEnd());
            if (start < 0 || BaseInputConnection.getComposingSpanStart(editable) >= 0) {
                publish();
                return;
            }
            field.beginBatchEdit();
            editable.replace(start, end, text);
            field.setSelection(start + text.length());
            field.endBatchEdit();
            publish();
        });
    }

    void hide() {
        activity.runOnUiThread(() -> {
            if (field == null) return;
            InputMethodManager keyboard = activity.getSystemService(InputMethodManager.class);
            keyboard.hideSoftInputFromWindow(field.getWindowToken(), 0);
            panel.dismiss();
            panel = null;
            field = null;
            draft = null;
        });
    }
}
