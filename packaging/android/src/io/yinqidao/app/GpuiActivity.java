package io.yinqidao.app;

import android.app.Activity;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.content.Context;
import android.content.Intent;
import android.util.Log;
import android.view.Choreographer;
import android.view.Display;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.widget.FrameLayout;
import java.util.concurrent.atomic.AtomicBoolean;

/** Activity host for the native GPUI single-window backend. */
public final class GpuiActivity extends Activity {
    static { System.loadLibrary("yinqidao_android_host"); }

    private native boolean nativeSurface(Surface surface, int w, int h, float scale, String files, boolean dark, boolean gles);
    private native void nativeAppearance(boolean dark);
    private native void nativeContentInsets(float bottomDp, float stageTopDp, float stageBottomDp);
    private native void nativeWork();
    private native long nativeFrame();
    private native void nativeDetach();
    private native void nativeDestroy();
    private native boolean nativeBack();
    private native boolean nativeOpenAudio(String path);
    private native void nativeFocus(boolean focused);
    private native void nativeVisibility(boolean visible);
    private native void nativeReducedMotion(boolean reduced);
    private native boolean nativeSeekTouch(int id, int phase, float x, float y);
    private native void nativeTouch(int id, int phase, float x, float y, float pressure);
    private native void nativeTouchMoves(float[] contacts, int count);
    private native boolean nativeHasInput();
    private native long nativeSelection();
    private native long nativeMarked();
    private native void nativeDocuments(String[] paths, String error);
    private native String nativeText(int start, int end);
    private native boolean nativeEdit(int operation, int start, int end, String value);
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final AtomicBoolean workPending = new AtomicBoolean();
    private final AtomicBoolean framePending = new AtomicBoolean();
    private RenderView view;
    private int viewOrientation;
    private int viewDensityDpi;
    private int viewWidthDp;
    private int viewHeightDp;
    private boolean destroyed;
    private Boolean attachedBackendGles;
    private boolean openKeyboardAfterFrame;
    private long lastStatusBarState;
    private boolean preferVerticalHomePan;
    private boolean lastImmersive;
    private int statusCanvasColor;
    private volatile int openAudioSerial;
    private boolean pendingOpenAudio;
    private java.nio.file.Path pendingPlaybackFile;
    private final java.util.concurrent.ThreadPoolExecutor audioDocumentWorker =
        new java.util.concurrent.ThreadPoolExecutor(1, 1, 0L, java.util.concurrent.TimeUnit.MILLISECONDS,
            new java.util.concurrent.ArrayBlockingQueue<>(1),
            task -> new Thread(task, "yinqidao-open-audio"),
            new java.util.concurrent.ThreadPoolExecutor.DiscardOldestPolicy());

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        applyTestOrientation(getIntent());
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        configureEdgeToEdge();
        installRenderView(getResources().getConfiguration().orientation);
        if (Build.VERSION.SDK_INT >= 33) registerSystemBack();
        if (state == null) handleAudioIntent(getIntent());
    }

    public void publishSystemMedia(boolean changed, boolean present, String title,
                                   String artist, String album, long duration, byte[] art,
                                   int state, long position) {
        // Native metadata sync arrives on its serialized worker; decode there,
        // never on the Activity/GPUI frame loop.
        final android.graphics.Bitmap cover = SystemMediaService.decodeCover(art);
        ui.post(() -> {
            if (!destroyed) SystemMediaService.accept(this, changed, present,
                title, artist, album, duration, cover, state, position);
        });
    }

    private void configureEdgeToEdge() {
        final android.view.Window window = getWindow();
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false);
        } else {
            window.getDecorView().setSystemUiVisibility(legacyBarFlags(false, !isDarkMode()));
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
        window.clearFlags(WindowManager.LayoutParams.FLAG_TRANSLUCENT_STATUS);
        if (Build.VERSION.SDK_INT >= 28) {
            final WindowManager.LayoutParams attributes = window.getAttributes();
            attributes.layoutInDisplayCutoutMode = Build.VERSION.SDK_INT >= 30
                ? WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                : WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(attributes);
        }
        // The app owns the backdrop under the system icons, including when the drawer is closed.
        window.setStatusBarColor(android.graphics.Color.TRANSPARENT);
        window.setNavigationBarColor(android.graphics.Color.TRANSPARENT);
        if (Build.VERSION.SDK_INT >= 29) {
            window.setStatusBarContrastEnforced(false);
            window.setNavigationBarContrastEnforced(false);
        }
    }

    @android.annotation.TargetApi(33)
    private void registerSystemBack() {
        getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
            android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::routeSystemBack);
    }

    private void routeSystemBack() {
        if (!destroyed && !nativeBack()) moveTaskToBack(true);
    }

    @Override public void onBackPressed() {
        routeSystemBack();
    }

    private void installRenderView(int orientation) {
        viewOrientation = orientation;
        final android.content.res.Configuration configuration = getResources().getConfiguration();
        viewDensityDpi = getResources().getDisplayMetrics().densityDpi;
        viewWidthDp = configuration.screenWidthDp;
        viewHeightDp = configuration.screenHeightDp;
        lastStatusBarState = 0;
        view = new RenderView(this);
        installWindowInsets(view);
        view.requestFocus();
    }

    private static int legacyBarFlags(boolean immersive, boolean darkIcons) {
        int flags = View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION;
        if (darkIcons) flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
        if (immersive) flags |= View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
            | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY;
        return flags;
    }

    private void updateStatusBar(long state, boolean immersive) {
        if (state == 0 || (lastStatusBarState == state && lastImmersive == immersive)) return;
        final int canvas = 0xff000000 | ((int) state & 0x00ffffff);
        final boolean darkIcons = android.graphics.Color.luminance(canvas) > 0.179f;
        if (Build.VERSION.SDK_INT >= 30) {
            final WindowInsetsController controller = getWindow().getDecorView().getWindowInsetsController();
            if (controller == null) return;
            if (lastStatusBarState == 0 || canvas != statusCanvasColor) {
                final int flags = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                    | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                controller.setSystemBarsAppearance(darkIcons ? flags : 0, flags);
            }
            if (lastStatusBarState == 0 || lastImmersive != immersive) {
                final int bars = WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars();
                if (immersive) {
                    controller.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                    controller.hide(bars);
                } else {
                    controller.show(bars);
                }
            }
        } else if (lastStatusBarState == 0 || canvas != statusCanvasColor || lastImmersive != immersive) {
            getWindow().getDecorView().setSystemUiVisibility(legacyBarFlags(immersive, darkIcons));
        }
        if (view != null && view.getParent() instanceof FrameLayout) {
            final FrameLayout root = (FrameLayout) view.getParent();
            if (lastStatusBarState == 0 || canvas != statusCanvasColor) root.setBackgroundColor(canvas);
            statusCanvasColor = canvas;
        }
        lastStatusBarState = state;
        lastImmersive = immersive;
    }

    private void installWindowInsets(RenderView renderView) {
        // Keep the producer and its swapchain at the real window size. Android
        // overlays the IME; only GPUI's content area needs to become shorter.
        final FrameLayout root = new FrameLayout(this);
        root.addView(renderView, new FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        root.setOnApplyWindowInsetsListener((target, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                final android.graphics.Insets safe = insets.getInsetsIgnoringVisibility(
                    WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                applyContentInsets(target, renderView, safe.left, safe.top, safe.right, safe.bottom,
                    insets.isVisible(WindowInsets.Type.ime()) ? insets.getInsets(WindowInsets.Type.ime()).bottom : 0);
                return WindowInsets.CONSUMED;
            }
            int left = insets.getStableInsetLeft(), top = insets.getStableInsetTop();
            int right = insets.getStableInsetRight(), bottom = insets.getStableInsetBottom();
            if (Build.VERSION.SDK_INT >= 28 && insets.getDisplayCutout() != null) {
                final android.view.DisplayCutout cutout = insets.getDisplayCutout();
                left = Math.max(left, cutout.getSafeInsetLeft());
                top = Math.max(top, cutout.getSafeInsetTop());
                right = Math.max(right, cutout.getSafeInsetRight());
                bottom = Math.max(bottom, cutout.getSafeInsetBottom());
            }
            applyContentInsets(target, renderView, left, top, right, bottom, insets.getSystemWindowInsetBottom());
            return insets.consumeSystemWindowInsets();
        });
        setContentView(root);
        root.requestApplyInsets();
    }

    private void applyContentInsets(View target, RenderView renderView, int left, int top, int right,
                                    int bottom, int keyboard) {
        // GPUI draws behind both bars. Only the horizontal cutout remains reserved by the host.
        setSafePadding(target, left, 0, right, 0);
        renderView.updateContentInsets(Math.max(0, keyboard - bottom), top, bottom);
    }

    private static void setSafePadding(View view, int left, int top, int right, int bottom) {
        if (view.getPaddingLeft() != left || view.getPaddingTop() != top
            || view.getPaddingRight() != right || view.getPaddingBottom() != bottom) {
            view.setPadding(left, top, right, bottom);
        }
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        applyTestOrientation(intent);
        handleAudioIntent(intent);
    }

    private void handleAudioIntent(Intent intent) {
        if (!Intent.ACTION_VIEW.equals(intent.getAction())) return;
        int serial = ++openAudioSerial;
        DocumentPicker.releasePlaybackFile(pendingPlaybackFile);
        pendingPlaybackFile = null;
        pendingOpenAudio = false;
        android.net.Uri document = intent.getData();
        audioDocumentWorker.execute(() -> {
            if (serial != openAudioSerial) return;
            java.nio.file.Path path = null;
            if (document != null) {
                try {
                    path = DocumentPicker.copyForPlayback(this, document, () -> serial != openAudioSerial);
                } catch (java.io.IOException | RuntimeException error) {
                    Log.w("YinQiDaoAndroid",
                        "Unable to read external audio document: " + error.getClass().getSimpleName());
                }
            }
            java.nio.file.Path prepared = path;
            ui.post(() -> {
                if (destroyed || serial != openAudioSerial) {
                    DocumentPicker.releasePlaybackFile(prepared);
                    return;
                }
                pendingPlaybackFile = prepared;
                pendingOpenAudio = true;
                deliverExternalAudio();
            });
        });
    }

    private void deliverExternalAudio() {
        if (!pendingOpenAudio || view == null || !view.nativeAttached) return;
        pendingOpenAudio = false;
        java.nio.file.Path path = pendingPlaybackFile;
        pendingPlaybackFile = null;
        if (!nativeOpenAudio(path == null ? null : path.toString())) {
            DocumentPicker.releasePlaybackFile(path);
        }
    }

    private void applyTestOrientation(Intent intent) {
        if ((getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) == 0) return;
        String orientation = intent.getStringExtra("test_orientation");
        if ("portrait".equals(orientation)) {
            setRequestedOrientation(android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT);
        } else if ("landscape".equals(orientation)) {
            setRequestedOrientation(android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE);
        } else if ("system".equals(orientation)) {
            setRequestedOrientation(android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
        }
    }

    private boolean isDarkMode() {
        return (getResources().getConfiguration().uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK)
            == android.content.res.Configuration.UI_MODE_NIGHT_YES;
    }

    @Override public void onConfigurationChanged(android.content.res.Configuration configuration) {
        super.onConfigurationChanged(configuration);
        nativeAppearance(isDarkMode());
        final boolean orientationChanged = configuration.orientation != viewOrientation
            && configuration.orientation != android.content.res.Configuration.ORIENTATION_UNDEFINED;
        final int densityDpi = getResources().getDisplayMetrics().densityDpi;
        final boolean viewportChanged = configuration.screenWidthDp != viewWidthDp
            || configuration.screenHeightDp != viewHeightDp;
        if (!destroyed && (orientationChanged || densityDpi != viewDensityDpi || viewportChanged)) {
            if (view != null && view.nativeAttached) {
                // Reuse the Rust window and app state, but use a new producer.
                // Some virtual displays keep scaling old Vulkan buffers after
                // a size change, even if orientation is unchanged. IME-only
                // size changes still use SurfaceHolder's regular resize path.
                nativeDetach();
                installRenderView(orientationChanged ? configuration.orientation : viewOrientation);
            } else {
                if (orientationChanged) viewOrientation = configuration.orientation;
                viewDensityDpi = densityDpi;
                viewWidthDp = configuration.screenWidthDp;
                viewHeightDp = configuration.screenHeightDp;
            }
        }
    }

    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (!destroyed) nativeFocus(focused);
    }
    @Override protected void onResume() {
        super.onResume();
        nativeReducedMotion(!android.animation.ValueAnimator.areAnimatorsEnabled());
        nativeVisibility(true);
    }
    @Override protected void onPause() {
        openKeyboardAfterFrame = false;
        nativeVisibility(false);
        super.onPause();
    }
    @Override protected void onDestroy() {
        destroyed = true;
        SystemMediaService.close(this);
        Choreographer.getInstance().removeFrameCallback(frameCallback);
        framePending.set(false);
        ++openAudioSerial;
        audioDocumentWorker.shutdownNow();
        DocumentPicker.releasePlaybackFile(pendingPlaybackFile);
        pendingPlaybackFile = null;
        nativeDestroy();
        super.onDestroy();
    }

    // Called by the Rust dispatcher, including from worker threads.
    public void queueNativeWork() {
        if (!workPending.compareAndSet(false, true)) return;
        ui.post(() -> {
            workPending.set(false);
            if (!destroyed) nativeWork();
        });
    }
    private final Choreographer.FrameCallback frameCallback = frameTimeNanos -> {
        // Clear before entering Rust so a frame can request its successor.
        framePending.set(false);
        if (destroyed) return;
        final long frameState = nativeFrame();
        preferVerticalHomePan = (frameState & Long.MIN_VALUE) != 0;
        final long immersiveBit = 1L << 62;
        final long stageBit = 1L << 61;
        updateStatusBar(frameState & (stageBit - 1L), (frameState & immersiveBit) != 0);
        // Keyboard opening still waits for GPUI's queued frame work. Normal
        // animation and scrolling do not enqueue a keyboard check per frame.
        if (openKeyboardAfterFrame) ui.post(this::showPendingKeyboard);
    };

    private void showPendingKeyboard() {
        if (destroyed || !openKeyboardAfterFrame) return;
        openKeyboardAfterFrame = false;
        if (!nativeHasInput()) return;
        final InputMethodManager ime = getSystemService(InputMethodManager.class);
        if (ime != null) {
            ime.restartInput(view);
            ime.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT);
        }
    }

    private void postNativeFrame() {
        if (destroyed) { framePending.set(false); return; }
        Choreographer.getInstance().postFrameCallback(frameCallback);
    }

    public void queueNativeFrame() {
        if (!framePending.compareAndSet(false, true)) return;
        if (Looper.myLooper() == ui.getLooper()) postNativeFrame();
        else ui.post(this::postNativeFrame);
    }
    public void queueNativeFinish() { ui.post(this::finish); }

    private void startDocumentActivity(android.content.Intent intent, int request) {
        // A full document browser can show Downloads even if an OEM defaults to
        // a recent-files-only picker for an unknown Minecraft package MIME type.
        if ("*/*".equals(intent.getType()) || "application/octet-stream".equals(intent.getType())) {
            for (String browser : new String[]{"com.android.documentsui", "com.google.android.documentsui"}) {
                try {
                    startActivityForResult(new android.content.Intent(intent).setPackage(browser), request);
                    return;
                } catch (android.content.ActivityNotFoundException | SecurityException unavailable) {
                    // This Android distribution may ship only its own browser.
                }
            }
        }
        startActivityForResult(intent, request);
    }

    private String[] documentExtensions = new String[0];

    public void queueDocumentPicker(boolean multiple, String[] extensions) {
        ui.post(() -> {
            if (destroyed) return;
            documentExtensions = extensions;
            try { startDocumentActivity(DocumentPicker.choose(multiple, extensions), DocumentPicker.REQUEST); }
            catch (android.content.ActivityNotFoundException ignored) {
                nativeDocuments(null, "Android system document picker is unavailable");
            }
        });
    }

    private native void nativeExport(String name, String error);
    private String exportSource;
    private String exportName;

    public void queueDocumentExport(String source, String name, String mime) {
        ui.post(() -> {
            if (destroyed) return;
            exportSource = source;
            exportName = name;
            try { startDocumentActivity(DocumentPicker.create(name, mime), DocumentPicker.EXPORT); }
            catch (RuntimeException error) {
                exportSource = null;
                exportName = null;
                nativeExport(null, "Android save dialog is unavailable");
            }
        });
    }

    private void handleExportResult(int result, android.content.Intent data) {
        String source = exportSource;
        String name = exportName;
        exportSource = null;
        exportName = null;
        if (source == null) return;
        if (result != RESULT_OK || data == null || data.getData() == null) {
            nativeExport(null, null);
            return;
        }
        new Thread(() -> {
            try {
                final String saved = DocumentPicker.export(this, java.nio.file.Paths.get(source), data.getData(), name);
                ui.post(() -> { if (!destroyed) nativeExport(saved, null); });
            } catch (SecurityException error) {
                ui.post(() -> { if (!destroyed) nativeExport(null, "Android did not grant write access. Choose another folder, such as Documents."); });
            } catch (java.io.IOException | RuntimeException error) {
                ui.post(() -> { if (!destroyed) nativeExport(null, "Unable to write the selected document"); });
            }
        }, "GPUI SAF export").start();
    }

    @Override protected void onActivityResult(int request, int result, android.content.Intent data) {
        super.onActivityResult(request, result, data);
        if (destroyed) return;
        if (request == DocumentPicker.EXPORT) {
            handleExportResult(result, data);
            return;
        }
        if (request != DocumentPicker.REQUEST) return;
        if (result != RESULT_OK || data == null) { nativeDocuments(null, null); return; }
        final String[] extensions = documentExtensions;
        documentExtensions = new String[0];
        new Thread(() -> {
            try {
                final String[] files = DocumentPicker.importSelected(this, data, extensions);
                ui.post(() -> { if (!destroyed) nativeDocuments(files, null); });
            } catch (DocumentPicker.SelectionException error) {
                ui.post(() -> { if (!destroyed) nativeDocuments(null, error.getMessage()); });
            } catch (java.io.IOException | RuntimeException error) {
                ui.post(() -> { if (!destroyed) nativeDocuments(null, "Unable to read the selected document"); });
            }
        }, "GPUI SAF import").start();
    }


    public void openExternalUrl(String target) {
        android.net.Uri uri = android.net.Uri.parse(target);
        String scheme = uri.getScheme();
        if (!"https".equalsIgnoreCase(scheme) && !"http".equalsIgnoreCase(scheme)) return;
        try { startActivity(new android.content.Intent(android.content.Intent.ACTION_VIEW, uri)); }
        catch (android.content.ActivityNotFoundException | SecurityException ignored) {}
    }
    public void writeClipText(String text) {
        android.content.ClipboardManager clipboard = getSystemService(android.content.ClipboardManager.class);
        if (clipboard != null) clipboard.setPrimaryClip(android.content.ClipData.newPlainText("YinQiDao", text));
    }
    public String readClipText() {
        android.content.ClipboardManager clipboard = getSystemService(android.content.ClipboardManager.class);
        if (clipboard == null) return null;
        android.content.ClipData clip = clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence value = clip.getItemAt(0).getText();
        return value != null ? value.toString() : null;
    }


    private final class RenderView extends SurfaceView implements SurfaceHolder.Callback {
        private static final int MAX_TOUCH_CONTACTS = 32;
        // MotionEvent pointer IDs are small integers; a float stores them exactly.
        // Allocate only on the first simultaneous move, then reuse the snapshot.
        private float[] touchContacts;
        private final HomePan homePan = new HomePan();
        private boolean nativeAttached;
        private int imeBottom, stageInsetTop, stageInsetBottom;
        private void updateContentInsets(int bottom, int topForStage, int bottomForStage) {
            if (view != this || (imeBottom == bottom && stageInsetTop == topForStage
                && stageInsetBottom == bottomForStage)) return;
            imeBottom = bottom;
            stageInsetTop = topForStage;
            stageInsetBottom = bottomForStage;
            Log.i("YinQiDaoAndroid", "GPUI IME inset " + bottom + " px");
            if (nativeAttached) dispatchContentInsets();
        }

        private void dispatchContentInsets() {
            final float density = getResources().getDisplayMetrics().density;
            nativeContentInsets(imeBottom / density, stageInsetTop / density, stageInsetBottom / density);
        }

        RenderView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
            getHolder().addCallback(this);
        }
        @Override public void surfaceCreated(SurfaceHolder holder) {
            requestDisplayCadence(holder.getSurface());
        }

        private void requestDisplayCadence(Surface surface) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || !surface.isValid()) return;
            final Display display = getDisplay();
            if (display == null) return;
            final Display.Mode active = display.getMode();
            float hz = active.getRefreshRate();
            for (Display.Mode mode : display.getSupportedModes()) {
                if (mode.getPhysicalWidth() == active.getPhysicalWidth()
                    && mode.getPhysicalHeight() == active.getPhysicalHeight()) {
                    hz = Math.max(hz, mode.getRefreshRate());
                }
            }
            if (!Float.isFinite(hz) || hz <= 0f) return;
            // Android 15 can cap game-category surfaces at 60 Hz without a vote.
            // A compositor hint keeps frame production driven by native VSync.
            try {
                surface.setFrameRate(hz, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
                Log.i("YinQiDaoAndroid", "GPUI Surface requested " + hz + " Hz");
            } catch (IllegalStateException | IllegalArgumentException error) {
                Log.w("YinQiDaoAndroid", "GPUI Surface frame-rate hint was not applied", error);
            }
        }
        @Override protected void onSizeChanged(int width, int height, int oldWidth, int oldHeight) {
            super.onSizeChanged(width, height, oldWidth, oldHeight);
            if (!destroyed && width > 0 && height > 0 && (width != oldWidth || height != oldHeight)) {
                // Some virtual displays retain the old buffer across an aspect change.
                // Match the producer's buffer to the actual measured view, not the display mode.
                getHolder().setFixedSize(width, height);
            }
        }

        @Override public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {
            if (!destroyed && view == this && w > 0 && h > 0) {
                if (w != getWidth() || h != getHeight()) return;
                // An orientation request can take effect after the first
                // Surface callback (notably on MuMu virtual displays).
                int orientation = getRequestedOrientation();
                if (orientation == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT && w > h
                    || orientation == android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE && h > w) return;
                Log.i("YinQiDaoAndroid", "Surface " + w + " × " + h + " for view " + getWidth() + " × " + getHeight());
                // Only first attachment can select a different backend. A resize or a
                // recreated surface must keep the live application's existing device.
                final boolean firstAttach = attachedBackendGles == null;
                boolean gles = firstAttach ? getIntent().getBooleanExtra("gpui_gles", true)
                    : attachedBackendGles;
                final float density = getResources().getDisplayMetrics().density;
                final String files = getFilesDir().getAbsolutePath();
                final boolean dark = isDarkMode();
                nativeAttached = nativeSurface(holder.getSurface(), w, h, density, files, dark, gles);
                if (!nativeAttached && firstAttach && !getIntent().getBooleanExtra("gpui_backend_strict", false)) {
                    Log.w("YinQiDaoAndroid", (gles ? "GLES" : "Vulkan") + " init failed; trying the alternate renderer");
                    gles = !gles;
                    nativeAttached = nativeSurface(holder.getSurface(), w, h, density, files, dark, gles);
                }
                if (nativeAttached && firstAttach) {
                    attachedBackendGles = gles;
                    Log.i("YinQiDaoAndroid", "GPUI renderer attached: " + (gles ? "GLES" : "Vulkan"));
                }
                if (nativeAttached) {
                    dispatchContentInsets();
                    deliverExternalAudio();
                }
                if (!nativeAttached) {
                    android.util.Log.e("YinQiDaoAndroid", "Requested GPUI renderer could not create a surface");
                }
            }
        }
        @Override public void surfaceDestroyed(SurfaceHolder holder) {
            if (view == this && nativeAttached) nativeDetach();
            nativeAttached = false;
        }
        private void touch(MotionEvent event, int index, int phase) {
            final float x = event.getX(index);
            final float y = event.getY(index);
            final int id = event.getPointerId(index);
            if (phase == 1 && !homePan.admit(x, y)) return;
            if (phase == 2 && homePan.finishPendingDrag(x, y)) {
                nativeTouch(id, 1, homePan.x(x), homePan.y(y), event.getPressure(index));
            }
            nativeTouch(id, phase, homePan.x(x), homePan.y(y), event.getPressure(index));
            // Present contact feedback before release. Motion remains coalesced by GPUI.
            if (phase == 0 || phase == 3) queueNativeFrame();
        }
        private void moveTouches(MotionEvent event) {
            final int count = event.getPointerCount();
            if (count <= 1 || count > MAX_TOUCH_CONTACTS) {
                for (int index = 0; index < count; ++index) touch(event, index, 1);
                return;
            }
            if (touchContacts == null) touchContacts = new float[4 * MAX_TOUCH_CONTACTS];
            for (int index = 0; index < count; ++index) {
                final int offset = 4 * index;
                touchContacts[offset] = event.getPointerId(index);
                touchContacts[offset + 1] = event.getX(index);
                touchContacts[offset + 2] = event.getY(index);
                touchContacts[offset + 3] = event.getPressure(index);
            }
            nativeTouchMoves(touchContacts, count);
        }
        private boolean seekGesture;
        private boolean seekTouch(MotionEvent event, int index, int phase) {
            return nativeSeekTouch(event.getPointerId(index), phase,
                event.getX(index), event.getY(index));
        }

        @Override public boolean onTouchEvent(MotionEvent event) {
            final int action = event.getActionMasked();
            if (action == MotionEvent.ACTION_DOWN) {
                seekGesture = seekTouch(event, 0, 0);
            }
            if (seekGesture) {
                switch (action) {
                    case MotionEvent.ACTION_MOVE: seekTouch(event, 0, 1); break;
                    case MotionEvent.ACTION_POINTER_DOWN:
                        // Cancel rather than seek when an additional finger joins.
                        seekTouch(event, event.getActionIndex(), 0);
                        break;
                    case MotionEvent.ACTION_UP:
                        seekTouch(event, event.getActionIndex(), 2);
                        seekGesture = false;
                        break;
                    case MotionEvent.ACTION_CANCEL:
                        seekTouch(event, 0, 3);
                        seekGesture = false;
                        break;
                    default: break;
                }
                queueNativeFrame();
                return true;
            }
            switch (action) {
                case MotionEvent.ACTION_DOWN:
                    requestFocus();
                    homePan.begin(preferVerticalHomePan, event.getX(), event.getY(),
                        getResources().getDisplayMetrics().density);
                    touch(event, event.getActionIndex(), 0);
                    break;
                case MotionEvent.ACTION_POINTER_DOWN:
                    homePan.reset(); // Native multi-touch keeps the original coordinates.
                    touch(event, event.getActionIndex(), 0);
                    break;
                case MotionEvent.ACTION_MOVE:
                    moveTouches(event);
                    break;
                case MotionEvent.ACTION_POINTER_UP:
                    touch(event, event.getActionIndex(), 2);
                    break;
                case MotionEvent.ACTION_UP:
                    touch(event, event.getActionIndex(), 2);
                    homePan.reset();
                    openKeyboardAfterFrame = true;
                    queueNativeFrame();
                    performClick();
                    break;
                case MotionEvent.ACTION_CANCEL:
                    for (int i = 0; i < event.getPointerCount(); ++i) touch(event, i, 3);
                    homePan.reset();
                    break;
                default: return super.onTouchEvent(event);
            }
            return true;
        }
        @Override public boolean performClick() { super.performClick(); return true; }

        @Override public boolean onCheckIsTextEditor() { return nativeHasInput(); }
        @Override public InputConnection onCreateInputConnection(EditorInfo out) {
            long selection = nativeSelection();
            if (selection < 0) return null;
            out.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            out.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI;
            out.initialSelStart = (int)(selection >>> 32);
            out.initialSelEnd = (int)selection;
            return new Editor(this);
        }
        @Override public boolean onKeyDown(int code, KeyEvent event) {
            if (nativeHasInput() && !event.isCtrlPressed() && !event.isMetaPressed()) {
                if (code == KeyEvent.KEYCODE_DEL) return new Editor(this).deleteSurroundingTextInCodePoints(1, 0);
                int unicode = event.getUnicodeChar();
                if (unicode > 0 && Character.isValidCodePoint(unicode)) {
                    return nativeEdit(0, -1, -1, new String(Character.toChars(unicode)));
                }
            }
            return super.onKeyDown(code, event);
        }
    }

    // Opt-in diagnostic for the dedicated preview Activity. Exercises the same
    // InputConnection as the Android keyboard without changing the device IME.
    private final class Editor extends BaseInputConnection {
        Editor(RenderView view) { super(view, true); }

        private void updateSelection() {
            final long range = nativeSelection();
            final InputMethodManager ime = getSystemService(InputMethodManager.class);
            final long marked = nativeMarked();
            if (range >= 0 && ime != null) {
                ime.updateSelection(view, (int)(range >>> 32), (int)range,
                    marked < 0 ? -1 : (int)(marked >>> 32), marked < 0 ? -1 : (int)marked);
            }
        }
        @Override public CharSequence getTextBeforeCursor(int length, int flags) {
            final long range = nativeSelection();
            if (range < 0) return "";
            final int start = (int)(range >>> 32);
            return nativeText(Math.max(0, start - Math.min(8192, Math.max(0,length))), start);
        }
        @Override public CharSequence getTextAfterCursor(int length, int flags) {
            final long range = nativeSelection();
            if (range < 0) return "";
            final int end = (int)range;
            return nativeText(end, end + Math.min(8192, Math.max(0,length)));
        }
        @Override public CharSequence getSelectedText(int flags) {
            long range = nativeSelection();
            if (range < 0) return null;
            return nativeText((int)(range >>> 32), (int)range);
        }
        @Override public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            long range = nativeSelection();
            if (range < 0) return null;
            ExtractedText result = new ExtractedText();
            result.text = nativeText(0, Integer.MAX_VALUE);
            result.selectionStart = (int)(range >>> 32);
            result.selectionEnd = (int)range;
            return result;
        }
        @Override public boolean finishComposingText() {
            boolean ok = nativeEdit(2, -1, -1, "");
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean setComposingText(CharSequence text, int newCursorPosition) {
            boolean ok = nativeEdit(1, -1, -1, text.toString());
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean commitText(CharSequence text, int newCursorPosition) {
            boolean ok = nativeEdit(0, -1, -1, text.toString());
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean deleteSurroundingText(int before, int after) {
            if (before < 0 || after < 0) return false;
            long range = nativeSelection();
            if (range < 0) return false;
            int start = (int)(range >>> 32), end = (int)range;
            return delete(Math.max(0, start - before), (int)Math.min(Integer.MAX_VALUE, (long)end + after));
        }
        @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            if (before < 0 || after < 0) return false;
            final long range = nativeSelection();
            if (range < 0) return false;
            final int start = (int)(range >>> 32), end = (int)range;
            final String text = nativeText(0, Integer.MAX_VALUE);
            if (text == null || end > text.length()) return false;
            return delete(text.offsetByCodePoints(start, -Math.min(before,text.codePointCount(0,start))),
                          text.offsetByCodePoints(end, Math.min(after,text.codePointCount(end,text.length()))));
        }
        private boolean delete(int start, int end) {
            if (start == end) return true;
            boolean ok = nativeEdit(0, start, end, "");
            if (ok) updateSelection();
            return ok;
        }
    }
}
