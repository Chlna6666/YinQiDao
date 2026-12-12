package io.yinqidao.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;

/** Native Android transport; the Rust audio engine stays the only playback owner. */
public final class SystemMediaService extends Service {
    private static final String CHANNEL = "now-playing";
    private static final int NOTIFICATION_ID = 3701;
    private static final String COMMAND = "io.yinqidao.app.MEDIA_COMMAND";
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final long ACTIONS = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
        | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_SKIP_TO_PREVIOUS
        | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_STOP;
    private static MediaSession session;
    private static boolean keepForeground;
    private static boolean foregroundRequested;
    private static SystemMediaService service;
    private static String currentTitle = "";
    private static String currentArtist = "";
    private static Bitmap cover;
    private static int lastState = PlaybackState.STATE_NONE;
    private static native void nativeMediaEvent(int action, long value);

    private static void publish(Context context, boolean changed, boolean present, String title,
                        String artist, String album, long duration, Bitmap image, int state,
                        long position) {
        if (!present) {
            close(context);
            return;
        }
        if (state == PlaybackState.STATE_STOPPED || state == PlaybackState.STATE_ERROR) {
            if (session != null) releaseSession(context);
            return;
        }
        final Context app = context.getApplicationContext();
        final boolean priorSession = session != null;
        if (!priorSession) {
            // An unloaded app should not replace the user's last active player.
            if (state != PlaybackState.STATE_PLAYING) return;
            if (!changed) {
                // During loading the Rust side may already have published metadata.
                // See the loading cache below, which keeps the complete latest track.
                title = pendingTitle; artist = pendingArtist; album = pendingAlbum;
                duration = pendingDuration; image = pendingArt;
            }
            ensureSession(app);
        }
        if (changed || !priorSession) {
            currentTitle = title;
            currentArtist = artist;
            cover = image;
            final android.media.MediaMetadata.Builder metadata =
                new android.media.MediaMetadata.Builder()
                    .putString(android.media.MediaMetadata.METADATA_KEY_TITLE, title)
                    .putString(android.media.MediaMetadata.METADATA_KEY_ARTIST, artist)
                    .putString(android.media.MediaMetadata.METADATA_KEY_ALBUM, album)
                    .putLong(android.media.MediaMetadata.METADATA_KEY_DURATION, duration);
            if (cover != null) metadata.putBitmap(android.media.MediaMetadata.METADATA_KEY_ALBUM_ART, cover);
            session.setMetadata(metadata.build());
        }
        final boolean notificationChanged = changed || !priorSession || lastState != state;
        lastState = state;
        keepForeground = state == PlaybackState.STATE_PLAYING
            || state == PlaybackState.STATE_BUFFERING && foregroundRequested;
        session.setPlaybackState(new PlaybackState.Builder().setActions(ACTIONS)
            .setState(state, Math.max(0, position), state == PlaybackState.STATE_PLAYING ? 1f : 0f,
                SystemClock.elapsedRealtime()).build());
        if (!notificationChanged) return;
        final Notification notification = notification(app);
        if (keepForeground && !foregroundRequested) {
            try {
                app.startService(new Intent(app, SystemMediaService.class));
                foregroundRequested = true;
            } catch (IllegalStateException | SecurityException error) {
                Log.w("YinQiDaoMedia", "Foreground media service could not start", error);
            }
        }
        if (service != null) {
            service.applyForeground(notification);
        } else if (!foregroundRequested) {
            app.getSystemService(NotificationManager.class).notify(NOTIFICATION_ID, notification);
        }
    }

    private static String pendingTitle = "", pendingArtist = "", pendingAlbum = "";
    private static long pendingDuration;
    private static Bitmap pendingArt;
    static void accept(Context context, boolean changed, boolean present, String title, String artist,
                       String album, long duration, Bitmap image, int state, long position) {
        if (changed && present) {
            pendingTitle = title;
            pendingArtist = artist;
            pendingAlbum = album;
            pendingDuration = duration;
            pendingArt = image;
        }
        publish(context, changed, present, title, artist, album, duration, image, state, position);
    }

    static Bitmap decodeCover(byte[] encoded) {
        if (encoded == null || encoded.length == 0) return null;
        final BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(encoded, 0, encoded.length, opts);
        if (opts.outWidth <= 0 || opts.outHeight <= 0) return null;
        opts.inJustDecodeBounds = false;
        int sample = 1;
        while (Math.max(opts.outWidth, opts.outHeight) / sample > 256) sample *= 2;
        opts.inSampleSize = sample;
        return BitmapFactory.decodeByteArray(encoded, 0, encoded.length, opts);
    }

    private static void ensureSession(Context app) {
        app.getSystemService(NotificationManager.class).createNotificationChannel(
            new NotificationChannel(CHANNEL, "音栖岛 · 正在播放", NotificationManager.IMPORTANCE_LOW));
        session = new MediaSession(app, "YinQiDao");
        session.setSessionActivity(appIntent(app));
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { nativeMediaEvent(1, 0); }
            @Override public void onPause() { nativeMediaEvent(2, 0); }
            @Override public void onSkipToPrevious() { nativeMediaEvent(3, 0); }
            @Override public void onSkipToNext() { nativeMediaEvent(4, 0); }
            @Override public void onStop() { nativeMediaEvent(5, 0); }
            @Override public void onSeekTo(long position) { nativeMediaEvent(6, position); }
        }, MAIN);
        session.setActive(true);
    }

    private static PendingIntent appIntent(Context app) {
        return PendingIntent.getActivity(app, 0,
            new Intent(app, GpuiActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private static PendingIntent action(Context app, int id) {
        return PendingIntent.getService(app, id,
            new Intent(app, SystemMediaService.class).setAction(COMMAND).putExtra("command", id),
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private static Notification notification(Context app) {
        final boolean playing = lastState == PlaybackState.STATE_PLAYING;
        final Notification.Builder builder = new Notification.Builder(app, CHANNEL)
            .setSmallIcon(app.getApplicationInfo().icon)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setCategory(Notification.CATEGORY_TRANSPORT)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setContentTitle(currentTitle)
            .setContentText(currentArtist)
            .setContentIntent(appIntent(app))
            .setOngoing(keepForeground)
            .setStyle(new Notification.MediaStyle().setMediaSession(session.getSessionToken())
                .setShowActionsInCompactView(0, 1, 2))
            .addAction(android.R.drawable.ic_media_previous, "上一首", action(app, 3))
            .addAction(playing ? android.R.drawable.ic_media_pause : android.R.drawable.ic_media_play,
                playing ? "暂停" : "播放", action(app, playing ? 2 : 1))
            .addAction(android.R.drawable.ic_media_next, "下一首", action(app, 4));
        if (cover != null) builder.setLargeIcon(cover);
        return builder.build();
    }

    private void applyForeground(Notification notification) {
        if (keepForeground) startForeground(NOTIFICATION_ID, notification);
        else {
            stopForeground(STOP_FOREGROUND_DETACH);
            getSystemService(NotificationManager.class).notify(NOTIFICATION_ID, notification);
            foregroundRequested = false;
            stopSelf();
        }
    }

    static void close(Context context) {
        pendingArt = null;
        pendingTitle = ""; pendingArtist = ""; pendingAlbum = ""; pendingDuration = 0L;
        releaseSession(context);
    }

    private static void releaseSession(Context context) {
        keepForeground = false;
        if (session != null) {
            session.setActive(false);
            session.release();
            session = null;
        }
        if (service != null) {
            service.stopForeground(STOP_FOREGROUND_REMOVE);
            service.stopSelf();
        }
        foregroundRequested = false;
        cover = null;
        lastState = PlaybackState.STATE_NONE;
        context.getSystemService(NotificationManager.class).cancel(NOTIFICATION_ID);
    }

    @Override public int onStartCommand(Intent intent, int flags, int id) {
        service = this;
        if (session == null) {
            stopSelf(id);
            return START_NOT_STICKY;
        }
        if (intent != null && COMMAND.equals(intent.getAction())) {
            final int command = intent.getIntExtra("command", 0);
            if (command > 0 && command <= 5) nativeMediaEvent(command, 0);
            if (!keepForeground) stopSelf(id);
        } else {
            final Notification notification = notification(this);
            applyForeground(notification);
        }
        return START_NOT_STICKY;
    }

    @Override public void onDestroy() {
        if (service == this) service = null;
        super.onDestroy();
    }

    @Override public IBinder onBind(Intent intent) { return null; }
}
