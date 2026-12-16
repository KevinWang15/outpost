package dev.outpost.android;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Build;

final class Notifications {
    static final int REQUEST = 0x4f52;
    private static final int ACTIVITY = 1;

    private static native void denied();

    static void request(OutpostActivity app) {
        if (Build.VERSION.SDK_INT >= 33 && app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED) {
            app.requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQUEST);
        } else {
            permissionResult(app);
        }
    }

    static void permissionResult(OutpostActivity app) {
        if (!app.getSystemService(NotificationManager.class).areNotificationsEnabled()) denied();
    }

    static void show(OutpostActivity app, boolean finished, boolean sound) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (!manager.areNotificationsEnabled()) {
            denied();
            return;
        }
        String id = sound ? "activity" : "activity-quiet";
        NotificationChannel channel = new NotificationChannel(id,
                sound ? "Agent activity" : "Silent agent activity",
                sound ? NotificationManager.IMPORTANCE_DEFAULT : NotificationManager.IMPORTANCE_LOW);
        manager.createNotificationChannel(channel);
        PendingIntent open = PendingIntent.getActivity(app, 0, new Intent(app, OutpostActivity.class),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Notification alert = new Notification.Builder(app, id)
                .setSmallIcon(app.getApplicationInfo().icon)
                .setContentTitle("Outpost")
                .setContentText(finished ? "An agent finished a turn" : "An agent needs you")
                .setContentIntent(open)
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .build();
        manager.notify(ACTIVITY, alert);
    }

    static void clear(OutpostActivity app) {
        app.getSystemService(NotificationManager.class).cancel(ACTIVITY);
    }
}
