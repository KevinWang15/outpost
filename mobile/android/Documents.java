package dev.outpost.android;

import android.app.Activity;
import android.app.Dialog;
import android.content.ClipboardManager;
import android.content.Intent;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.view.ViewGroup.LayoutParams;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.LinearLayout;
import java.io.*;
import java.util.concurrent.CompletableFuture;

/** System document access. No shared-storage permission or raw provider paths. */
final class Documents {
    static final int REQUEST = 0x4f50;
    private final Activity activity;
    private CompletableFuture<Uri> pending;

    Documents(Activity activity) { this.activity = activity; }

    // Outpost supplies a sandboxed srcdoc. Give it neither a file URL nor
    // a JavaScript bridge to the activity or its authenticated connections.
    void preview(String html) {
        Dialog dialog = new Dialog(activity, android.R.style.Theme_DeviceDefault_NoActionBar);
        LinearLayout layout = new LinearLayout(activity);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setFitsSystemWindows(true);
        Button done = new Button(activity);
        done.setText("Done");
        done.setOnClickListener(v -> dialog.dismiss());
        layout.addView(done, LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
        WebView view = new WebView(activity);
        view.setWebViewClient(new WebViewClient() {
            @Override public boolean onRenderProcessGone(WebView view, android.webkit.RenderProcessGoneDetail detail) {
                dialog.dismiss();
                return true;
            }
        });
        view.getSettings().setAllowFileAccess(false);
        view.getSettings().setAllowContentAccess(false);
        view.getSettings().setJavaScriptEnabled(true);
        layout.addView(view, new LinearLayout.LayoutParams(LayoutParams.MATCH_PARENT, 0, 1));
        dialog.setContentView(layout);
        dialog.setOnDismissListener(d -> {
            layout.removeView(view);
            view.destroy();
        });
        dialog.show();
        view.loadDataWithBaseURL(null, html, "text/html", "UTF-8", null);
    }

    void finish(Uri uri) {
        if (pending != null) pending.complete(uri);
        pending = null;
    }

    // Called by a background worker. Only launching the picker uses the UI thread.
    String perform(int op, String path) throws Exception {
        File local = new File(path);
        Uri uri;
        if (op == 2) {
            var clipboard = activity.getSystemService(ClipboardManager.class).getPrimaryClip();
            uri = clipboard == null || clipboard.getItemCount() == 0 ? null : clipboard.getItemAt(0).getUri();
            if (uri == null) throw new IOException("Copy an image first");
        } else {
            var result = new CompletableFuture<Uri>();
            activity.runOnUiThread(() -> {
                if (activity.isDestroyed() || pending != null) {
                    result.complete(null);
                    return;
                }
                pending = result;
                Intent intent = new Intent(op == 1 ? Intent.ACTION_CREATE_DOCUMENT : Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType(op == 1 ? "application/octet-stream" : "*/*");
                if (op == 1) intent.putExtra(Intent.EXTRA_TITLE, local.getName());
                try { activity.startActivityForResult(intent, REQUEST); }
                catch (RuntimeException error) {
                    pending = null;
                    result.completeExceptionally(error);
                }
            });
            uri = result.get();
            if (uri == null) return null;
        }
        if (!"content".equals(uri.getScheme())) throw new IOException("Expected a document URI");
        var resolver = activity.getContentResolver();
        if (op == 1) {
            try (InputStream in = new FileInputStream(local); OutputStream out = resolver.openOutputStream(uri,"wt")) {
                copy(in, out, Long.MAX_VALUE);
            }
            return local.getName();
        }
        String name = op == 2 ? "clipboard" : "file";
        if (op != 2) {
            try (var cursor = resolver.query(uri, new String[]{OpenableColumns.DISPLAY_NAME},null,null,null)) {
                if (cursor != null && cursor.moveToFirst()) name = cursor.getString(0);
            }
        }
        if (name == null || name.trim().isEmpty() || name.equals(".") || name.equals("..")
            || name.contains("/") || name.contains("\\")) throw new IOException("Invalid document name");
        File destination = new File(local, name);
        if (!destination.createNewFile()) throw new IOException("File exists");
        try (InputStream in = resolver.openInputStream(uri); OutputStream out = new FileOutputStream(destination)) {
            copy(in, out, (op == 2 ? 128L : 512L) << 20);
        }
        return name;
    }

    private static void copy(InputStream in, OutputStream out, long limit) throws IOException {
        byte[] buffer = new byte[65536];
        int count;
        while ((count = in.read(buffer)) != -1) {
            if ((limit -= count) < 0) throw new IOException("File is too large");
            out.write(buffer,0,count);
        }
    }
}
