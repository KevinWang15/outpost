package dev.gpui.mobile;

import android.content.Intent;
import android.graphics.Rect;
import android.content.res.AssetFileDescriptor;
import android.media.AudioAttributes;
import android.media.MediaPlayer;
import android.net.Uri;
import java.io.IOException;
import android.os.Bundle;
import android.view.View;

/** Keep the Java class name expected by the platform's JNI bindings.
 * GpuiInputActivity supplies the Android IME and accessibility bridge. */
public final class GpuiActivity extends GpuiInputActivity {
    private static native void nativeOnDeepLink(String link);

    private static native void nativeKeyboardInset(float bottom);
    private int lastOverlap;
    private final Documents documents = new Documents(this);

    public String document(int op, String path) throws Exception {
        return documents.perform(op, path);
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        if (request == Documents.REQUEST) {
            documents.finish(result == RESULT_OK && data != null ? data.getData() : null);
        } else super.onActivityResult(request, result, data);
    }

    @Override protected void onDestroy() {
        documents.finish(null);
        super.onDestroy();
    }

    @Override protected void onCreate(Bundle savedState) {
        super.onCreate(savedState);
        View surface = gpuiA11yHost();
        Rect frame = new Rect();
        int[] origin = new int[2];
        surface.getViewTreeObserver().addOnGlobalLayoutListener(() -> {
            surface.getWindowVisibleDisplayFrame(frame);
            surface.getLocationOnScreen(origin);
            // Older Android versions resize the surface itself. Count only
            // the portion actually covered, avoiding a second keyboard gap.
            int overlap = Math.max(0, origin[1] + surface.getHeight() - frame.bottom);
            if (overlap != lastOverlap && frame.height() > 0) {
                lastOverlap = overlap;
                nativeKeyboardInset(overlap / getResources().getDisplayMetrics().density);
            }
        });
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
