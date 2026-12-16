package dev.gpui.mobile;

import android.content.Intent;
import android.graphics.Rect;
import android.content.res.AssetFileDescriptor;
import android.media.AudioAttributes;
import android.media.MediaPlayer;
import android.net.Uri;
import java.io.IOException;
import android.os.Bundle;
import android.view.HapticFeedbackConstants;
import android.view.View;
import android.view.WindowInsets;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

/** Keep the Java class name expected by the platform's JNI bindings.
 * GpuiInputActivity supplies the Android IME and accessibility bridge. */
public final class GpuiActivity extends GpuiInputActivity {
    private static native void nativeOnDeepLink(String link);

    private static native void nativeInsets(float left, float top, float right, float bottom,
                                             boolean keyboardVisible);
    private final Rect lastInsets = new Rect(0, 0, 0, -1);
    private boolean lastKeyboardVisible;
    private final Editor editor = new Editor(this);
    private final Documents documents = new Documents(this);
    private final Dictation dictation = new Dictation(this);

    private void feedback(int effect) {
        runOnUiThread(() -> getWindow().getDecorView().performHapticFeedback(effect));
    }

    public void selectionFeedback() { feedback(HapticFeedbackConstants.CLOCK_TICK); }
    public void impactFeedback() { feedback(HapticFeedbackConstants.VIRTUAL_KEY); }
    public void holdFeedback() { feedback(HapticFeedbackConstants.LONG_PRESS); }

    public void requestNotifications() { runOnUiThread(() -> Notifications.request(this)); }
    public void clearNotifications() { runOnUiThread(() -> Notifications.clear(this)); }
    public void showNotification(boolean finished, boolean sound) {
        runOnUiThread(() -> Notifications.show(this, finished, sound));
    }

    public void dictate(long id, String command, String language) {
        runOnUiThread(() -> dictation.command(id, command, language));
    }

    @Override public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        if (code == Dictation.REQUEST) dictation.permissionResult();
        else if (code == Notifications.REQUEST) Notifications.permissionResult(this);
        else super.onRequestPermissionsResult(code, permissions, results);
    }

    @Override protected void onStop() {
        dictation.cancel();
        super.onStop();
    }

    public String document(int op, String path) throws Exception {
        return documents.perform(op, path);
    }

    public void previewHtml(String html) {
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed()) return;
            try {
                documents.preview(html);
            } catch (RuntimeException e) {
                // WebView can be unavailable while its system provider is being updated.
                android.widget.Toast.makeText(this, "Couldn’t open the visualization.",
                        android.widget.Toast.LENGTH_SHORT).show();
            }
        });
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        if (request == Documents.REQUEST) {
            documents.finish(result == RESULT_OK && data != null ? data.getData() : null);
        } else super.onActivityResult(request, result, data);
    }

    @Override public void onWindowFocusChanged(boolean focused) {
        // The editor panel is part of this Activity. NativeActivity would
        // otherwise pause GPUI when the keyboard switches to the editor.
        // Normal backgrounding still reaches NativeActivity.onPause().
        if (!focused && editor.showing()) return;
        super.onWindowFocusChanged(focused);
        // Switching straight from Compose to typing may focus GPUI's input
        // proxy while the panel still owns the IME. Retry on the next UI turn.
        if (focused) getWindow().getDecorView().post(this::showKeyboard);
    }

    // Android's Back gesture can hide the keyboard without changing focus.
    // Reuse GPUI's current input connection so an active IME isn't reset.
    public void showKeyboard() {
        runOnUiThread(() -> {
            if (getCurrentFocus() instanceof EditText input && input.hasWindowFocus()) {
                getSystemService(InputMethodManager.class).showSoftInput(input, 0);
            }
        });
    }

    @Override protected void onDestroy() {
        editor.hide();
        documents.finish(null);
        super.onDestroy();
    }

    @Override protected void onCreate(Bundle savedState) {
        super.onCreate(savedState);
        View surface = gpuiA11yHost();
        if (android.os.Build.VERSION.SDK_INT >= 35) {
            // This surface is edge to edge. getWindowVisibleDisplayFrame can
            // retain the old keyboard height after a Back gesture.
            getWindow().getDecorView().setOnApplyWindowInsetsListener((view, insets) -> {
                int types = WindowInsets.Type.ime() | WindowInsets.Type.systemBars()
                        | WindowInsets.Type.displayCutout();
                var edges = insets.getInsets(types);
                updateInsets(edges.left, edges.top, edges.right, edges.bottom, insets);
                return view.onApplyWindowInsets(insets);
            });
            return;
        }
        Rect frame = new Rect();
        int[] origin = new int[2];
        surface.getViewTreeObserver().addOnGlobalLayoutListener(() -> {
            surface.getWindowVisibleDisplayFrame(frame);
            surface.getLocationOnScreen(origin);
            // Older Android versions resize the surface itself. Count only
            // the portion actually covered, avoiding a second keyboard gap.
            int overlap = Math.max(0, origin[1] + surface.getHeight() - frame.bottom);
            if (frame.height() > 0) updateInsets(0, 0, 0, overlap, surface.getRootWindowInsets());
        });
    }

    private void updateInsets(int left, int top, int right, int bottom, WindowInsets insets) {
        if (isFinishing() || isDestroyed()) return;
        // A resized surface can have zero overlap with a visible keyboard.
        boolean visible = bottom > 0;
        if (insets != null) {
            visible = android.os.Build.VERSION.SDK_INT >= 30
                    ? insets.isVisible(WindowInsets.Type.ime())
                    : insets.getSystemWindowInsetBottom() > insets.getStableInsetBottom() || visible;
        }
        if (visible == lastKeyboardVisible && left == lastInsets.left && right == lastInsets.right
                && top == lastInsets.top && bottom == lastInsets.bottom) return;
        lastInsets.set(left, top, right, bottom);
        lastKeyboardVisible = visible;
        float scale = getResources().getDisplayMetrics().density;
        nativeInsets(left / scale, top / scale, right / scale, bottom / scale, visible);
    }

    public int foregroundAlerts(int update) {
        var settings = getPreferences(MODE_PRIVATE);
        if (update >= 0) settings.edit().putInt("foregroundAlerts", update).apply();
        return settings.getInt("foregroundAlerts", 0);
    }

    public void playChime() {
        runOnUiThread(() -> {
            if (!hasWindowFocus()) return;
            MediaPlayer player = new MediaPlayer();
            try (AssetFileDescriptor wav = getAssets().openFd("attention-bell.wav")) {
                player.setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_NOTIFICATION_EVENT)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build());
                player.setDataSource(wav);
                player.setOnPreparedListener(p -> {
                    if (hasWindowFocus()) p.start();
                    else p.release();
                });
                player.setOnCompletionListener(MediaPlayer::release);
                player.setOnErrorListener((p, what, extra) -> { p.release(); return true; });
                player.prepareAsync();
            } catch (IOException | RuntimeException error) {
                player.release();
            }
        });
    }

    // Invoked from the GPUI background executor. Secrets never go through intents.
    public String savedLogin(String operation, String value) throws Exception {
        return AccountStore.perform(getApplicationContext(), operation, value);
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        Uri uri = intent.getData();
        if (Intent.ACTION_VIEW.equals(intent.getAction()) && uri != null
                && "outpost".equals(uri.getScheme()) && "login".equals(uri.getHost())) {
            nativeOnDeepLink(uri.toString());
        }
    }
}
