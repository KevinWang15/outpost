package dev.gpui.mobile;

import android.content.Intent;
import android.graphics.Rect;
import android.net.Uri;
import android.os.Bundle;
import android.view.View;

/** Keep the Java class name expected by the platform's JNI bindings.
 * GpuiInputActivity supplies the Android IME and accessibility bridge. */
public final class GpuiActivity extends GpuiInputActivity {
    private static native void nativeOnDeepLink(String link);

    private static native void nativeKeyboardInset(float bottom);
    private int lastOverlap;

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
