/**
 * Saved DVR clips browser for a paired host: lists saved replay/manual clips ({@code dvr.clips}),
 * downloads MP4 clips into {@code Movies/Nightjar} ({@code dvr.clips.download}) with Android
 * Share Sheet integration ({@code ACTION_SEND} {@code video/mp4}), and deletes clips
 * ({@code dvr.clips.delete}) when this device holds Host control permission.
 */
package com.limelight;

import android.app.Application;
import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.text.format.DateUtils;
import android.text.format.Formatter;
import android.view.Gravity;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import androidx.activity.OnBackPressedCallback;
import androidx.lifecycle.AndroidViewModel;
import androidx.lifecycle.MutableLiveData;
import androidx.lifecycle.ViewModelProvider;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.google.android.material.progressindicator.LinearProgressIndicator;
import com.limelight.binding.PlatformBinding;
import com.limelight.computers.ComputerManagerService;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.JniNativeApiTransport;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiTransport;
import com.limelight.nativeapi.NativeCapabilities;
import com.limelight.nativeapi.NativeDvrClips;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.ui.ActionSheet;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.ui.NightjarActivity;
import com.limelight.ui.SubPageFocus;
import com.limelight.ui.TopAppBar;
import com.limelight.utils.UiHelper;

import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CancellationException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Browse, save to Movies, share, and delete saved Stream DVR clips from a paired host. */
public final class DvrClipsActivity extends NightjarActivity {
    public static final String EXTRA_PC_UUID = "dvr_clips_pc_uuid";
    public static final String EXTRA_PC_NAME = "dvr_clips_pc_name";
    static final int PAGE_LIMIT = 50;

    private LinearLayout content;
    private ClipsWork work;
    private boolean bound;
    private ActionSheet clipSheet;
    private TextView downloadStatusView;
    private LinearProgressIndicator downloadProgressBar;
    private MaterialButton downloadCancelButton;
    private final ServiceConnection service = new ServiceConnection() {
        @Override public void onServiceConnected(ComponentName name, IBinder binder) {
            if (!(binder instanceof ComputerManagerService.ComputerManagerBinder)) return;
            start((ComputerManagerService.ComputerManagerBinder) binder);
        }
        @Override public void onServiceDisconnected(ComponentName name) { }
    };

    /** Opens the saved DVR clips browser for {@code computer}. */
    public static void open(android.app.Activity activity, ComputerDetails computer) {
        activity.startActivity(new Intent(activity, DvrClipsActivity.class)
                .putExtra(EXTRA_PC_UUID, computer.uuid)
                .putExtra(EXTRA_PC_NAME, computer.displayName()));
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        UiHelper.setLocale(this);
        super.onCreate(savedInstanceState);
        FrameLayout page = TopAppBar.setUpPage(this, R.string.dvr_clips_title, this::finish);
        content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        TopAppBar.addScrollingBody(page, content);
        work = new ViewModelProvider(this).get(ClipsWork.class);
        work.changed.observe(this, ignored -> refresh());
        work.downloadProgressChanged.observe(this, ignored -> updateDownloadProgressInPlace());
        work.shareEvent.observe(this, share -> {
            if (share != null) {
                work.shareEvent.setValue(null);
                launchShare(share.uri, share.title);
            }
        });
        work.toastEvent.observe(this, msg -> {
            if (msg != null) {
                work.toastEvent.setValue(null);
                Toast.makeText(this, msg, Toast.LENGTH_LONG).show();
            }
        });
        getOnBackPressedDispatcher().addCallback(this, new OnBackPressedCallback(true) {
            @Override public void handleOnBackPressed() { finish(); }
        });
        bound = bindService(new Intent(this, ComputerManagerService.class), service, BIND_AUTO_CREATE);
        refresh();
        UiHelper.notifyNewRootView(this);
    }

    private void start(ComputerManagerService.ComputerManagerBinder binder) {
        if (work.initialized || work.loading) return;
        String uuid = getIntent().getStringExtra(EXTRA_PC_UUID);
        if (uuid == null || uuid.isEmpty()) {
            work.fail(getString(R.string.folders_pair_first));
            return;
        }
        work.startFromService(uuid, binder);
    }

    private void refresh() {
        android.view.View focused = getCurrentFocus();
        Object focusTag = focused != null && isDescendant(content, focused) ? focused.getTag() : null;
        content.removeAllViews();
        downloadStatusView = null;
        downloadProgressBar = null;
        downloadCancelButton = null;
        String pc = getIntent().getStringExtra(EXTRA_PC_NAME);
        text(R.style.TextAppearance_Nightjar_Body,
                getString(R.string.dvr_clips_on_pc, pc == null ? "" : pc));
        if (work.quotaLimitBytes > 0) {
            text(R.style.TextAppearance_Nightjar_Supporting, getString(R.string.dvr_clips_quota,
                    Formatter.formatShortFileSize(this, work.quotaUsedBytes),
                    Formatter.formatShortFileSize(this, work.quotaLimitBytes)));
        }
        if (work.activeDownloadTitle != null) {
            downloadStatusView = text(R.style.TextAppearance_Nightjar_Supporting, "");
            downloadProgressBar = new LinearProgressIndicator(this);
            downloadProgressBar.setTag("download_progress");
            content.addView(downloadProgressBar);
            downloadCancelButton = button(R.attr.nightjarButtonTonalStyle,
                    getString(work.activeDownloadCancelling
                            ? R.string.dvr_clips_cancelling
                            : android.R.string.cancel),
                    !work.activeDownloadCancelling, R.drawable.ic_close,
                    "cancel_download", work::cancelDownload);
            updateDownloadProgressInPlace();
        } else if (work.loading) {
            text(R.style.TextAppearance_Nightjar_Supporting, getString(R.string.dvr_clips_loading));
            LinearProgressIndicator bar = new LinearProgressIndicator(this);
            bar.setIndeterminate(true);
            content.addView(bar);
        }
        if (work.error != null) {
            TextView error = text(R.style.TextAppearance_Nightjar_Body, work.error);
            error.setTextColor(MaterialColors.getColor(error, androidx.appcompat.R.attr.colorError));
            if (!work.loading) {
                button(R.attr.nightjarButtonTonalStyle, getString(R.string.folders_retry), true, 0,
                        "retry", work::reload);
            }
        }
        boolean busy = work.loading || work.activeDownloadTitle != null || work.deletingId != null;
        if (work.loaded && work.clips.isEmpty() && work.error == null) {
            text(R.style.TextAppearance_Nightjar_Supporting, getString(R.string.dvr_clips_empty));
        }
        for (NativeDvrClips.Clip clip : work.clips) {
            clipButton(clip, !busy);
        }
        if (work.nextCursor != null && !busy) {
            button(R.attr.nightjarButtonTonalStyle, getString(R.string.dvr_clips_load_more), true, 0,
                    "load_more", work::loadMore);
        }
        android.view.View restore = focusTag != null ? content.findViewWithTag(focusTag) : null;
        if (restore != null && restore.isEnabled() && restore.requestFocus()) {
            return;
        }
        SubPageFocus.apply(this, findViewById(R.id.page_content));
    }

    private void updateDownloadProgressInPlace() {
        if (downloadStatusView == null || downloadProgressBar == null || work.activeDownloadTitle == null) {
            return;
        }
        if (work.activeDownloadCancelling) {
            downloadStatusView.setText(R.string.dvr_clips_cancelling);
            downloadProgressBar.setIndeterminate(true);
            if (downloadCancelButton != null) {
                downloadCancelButton.setEnabled(false);
                downloadCancelButton.setText(R.string.dvr_clips_cancelling);
            }
            return;
        }
        long total = work.activeDownloadTotalBytes;
        long done = Math.max(0L, work.activeDownloadDoneBytes);
        if (total > 0L) {
            long clampedDone = Math.min(done, total);
            int pct = (int) Math.min(100L, Math.round((clampedDone * 100.0) / total));
            int permille = (int) Math.min(1000L, Math.round((clampedDone * 1000.0) / total));
            if (downloadProgressBar.isIndeterminate()) {
                downloadProgressBar.setIndeterminate(false);
            }
            downloadProgressBar.setMax(1000);
            downloadProgressBar.setProgress(permille);
            downloadStatusView.setText(getString(R.string.dvr_clips_downloading_progress,
                    work.activeDownloadTitle, pct,
                    Formatter.formatShortFileSize(this, clampedDone),
                    Formatter.formatShortFileSize(this, total)));
        } else {
            if (!downloadProgressBar.isIndeterminate()) {
                downloadProgressBar.setIndeterminate(true);
            }
            downloadStatusView.setText(getString(R.string.dvr_clips_downloading, work.activeDownloadTitle));
        }
    }

    private CharSequence clipRowText(NativeDvrClips.Clip clip) {
        StringBuilder second = new StringBuilder();
        second.append(getString(clip.isManual() ? R.string.dvr_clips_kind_manual : R.string.dvr_clips_kind_replay));
        if (clip.recovered) {
            second.append(" · ").append(getString(R.string.dvr_clips_recovered));
        }
        String spec = clip.formattedSpec();
        if (!spec.isEmpty()) {
            second.append(" · ").append(spec);
        }
        if (clip.sizeBytes > 0) {
            second.append(" · ").append(Formatter.formatShortFileSize(this, clip.sizeBytes));
        }
        if (clip.createdUnixMs > 0) {
            String when = DateUtils.formatDateTime(this, clip.createdUnixMs,
                    DateUtils.FORMAT_SHOW_DATE | DateUtils.FORMAT_SHOW_TIME | DateUtils.FORMAT_ABBREV_ALL);
            second.append(" · ").append(when);
        }
        String title = clip.displayTitle() + " · " + clip.formattedDuration();
        android.text.SpannableStringBuilder text = new android.text.SpannableStringBuilder(title).append('\n');
        int start = text.length();
        text.append(second);
        text.setSpan(new android.text.style.TextAppearanceSpan(this, R.style.TextAppearance_Nightjar_Supporting),
                start, text.length(), 0);
        int subColor = MaterialColors.getColor(content, com.google.android.material.R.attr.colorOnSurfaceVariant);
        text.setSpan(new android.text.style.ForegroundColorSpan(subColor), start, text.length(), 0);
        return text;
    }

    private void clipButton(NativeDvrClips.Clip clip, boolean enabled) {
        MaterialButton button = new MaterialButton(this, null, R.attr.nightjarButtonTextStyle);
        button.setText(clipRowText(clip));
        button.setAllCaps(false);
        button.setEnabled(enabled);
        button.setTag("clip:" + clip.id);
        int onSurface = MaterialColors.getColor(content, com.google.android.material.R.attr.colorOnSurface);
        int onSurfaceVariant = MaterialColors.getColor(content, com.google.android.material.R.attr.colorOnSurfaceVariant);
        button.setTextColor(onSurface);
        button.setIconResource(R.drawable.ic_video);
        button.setIconTint(android.content.res.ColorStateList.valueOf(onSurfaceVariant));
        button.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        button.setTextAlignment(android.view.View.TEXT_ALIGNMENT_VIEW_START);
        int minHeight = getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
        button.setMinHeight(minHeight);
        button.setMinimumHeight(minHeight);
        int padV = Math.round(10 * getResources().getDisplayMetrics().density);
        button.setPaddingRelative(button.getPaddingStart(), padV, button.getPaddingEnd(), padV);
        button.setOnClickListener(view -> showClipActions(clip));
        content.addView(button, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
    }

    private void showClipActions(NativeDvrClips.Clip clip) {
        if (clipSheet != null && clipSheet.isShowing()) return;
        ActionSheet sheet = new ActionSheet(this, clip.displayTitle());
        String spec = clip.formattedSpec();
        String size = Formatter.formatShortFileSize(this, clip.sizeBytes);
        sheet.setSubtitle(spec.isEmpty()
                ? clip.formattedDuration() + " · " + size
                : clip.formattedDuration() + " · " + spec + " · " + size);
        sheet.addAction(R.drawable.ic_download, getString(R.string.dvr_clips_save)).setOnClickListener(v -> {
            sheet.dismiss();
            work.downloadClip(clip, false);
        });
        sheet.addAction(R.drawable.ic_share, getString(R.string.dvr_clips_save_and_share)).setOnClickListener(v -> {
            sheet.dismiss();
            work.downloadClip(clip, true);
        });
        if (work.canDelete) {
            sheet.addDivider();
            sheet.addDestructiveAction(R.drawable.ic_delete, getString(R.string.dvr_clips_delete))
                    .setOnClickListener(v -> {
                        sheet.dismiss();
                        confirmDelete(clip);
                    });
        } else {
            sheet.addNote(sheet.addGroup(), getString(R.string.dvr_clips_delete_permission), false);
        }
        sheet.sizeActionsForTelevision();
        clipSheet = sheet;
        sheet.setOnDismissListener(d -> {
            if (clipSheet == sheet) clipSheet = null;
        });
        sheet.show();
    }

    private void confirmDelete(NativeDvrClips.Clip clip) {
        String pc = getIntent().getStringExtra(EXTRA_PC_NAME);
        androidx.appcompat.app.AlertDialog dialog = new NavigationDialogBuilder(this).startOnCancel()
                .setTitle(R.string.dvr_clips_delete)
                .setMessage(getString(R.string.dvr_clips_delete_confirm, clip.displayTitle(), pc == null ? "" : pc))
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(R.string.dvr_clips_delete, (d, which) -> work.deleteClip(clip))
                .create();
        UiHelper.markDestructive(dialog);
        UiHelper.showDialog(this, dialog);
    }

    private void launchShare(Uri uri, String title) {
        Intent send = DvrClipsStorage.createShareIntent(uri, title);
        try {
            startActivity(Intent.createChooser(send, getString(R.string.dvr_clips_share_title)));
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.dvr_clips_no_share_app, Toast.LENGTH_LONG).show();
        }
    }

    private TextView text(int appearance, CharSequence value) {
        TextView view = new TextView(this);
        view.setTextAppearance(this, appearance);
        view.setText(value);
        content.addView(view);
        return view;
    }

    private MaterialButton button(int styleAttr, String text, boolean enabled, int icon, Object tag, Runnable action) {
        MaterialButton button = new MaterialButton(this, null, styleAttr);
        button.setText(text);
        button.setAllCaps(false);
        button.setEnabled(enabled);
        button.setTag(tag);
        int minHeight = getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
        button.setMinHeight(minHeight);
        button.setMinimumHeight(minHeight);
        if (icon != 0) {
            button.setIconResource(icon);
        }
        if (styleAttr == R.attr.nightjarButtonTextStyle) {
            button.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        }
        button.setOnClickListener(view -> action.run());
        content.addView(button);
        return button;
    }

    private static boolean isDescendant(android.view.View parent, android.view.View view) {
        for (android.view.ViewParent p = view.getParent(); p != null; p = p.getParent()) {
            if (p == parent) return true;
        }
        return false;
    }

    @Override
    protected void onDestroy() {
        if (clipSheet != null && clipSheet.isShowing()) {
            clipSheet.dismiss();
            clipSheet = null;
        }
        if (bound) {
            bound = false;
            unbindService(service);
        }
        super.onDestroy();
    }

    /** Event payload for opening the Android share sheet after saving a clip. */
    static final class ShareRequest {
        final Uri uri;
        final String title;

        ShareRequest(Uri uri, String title) {
            this.uri = uri;
            this.title = title;
        }
    }

    /** ViewModel owning background Native API calls for listing, downloading, and deleting clips. */
    public static final class ClipsWork extends AndroidViewModel {
        /** Factory for building the bound {@link NativeApiClient}; tests override this seam. */
        interface ClientFactory {
            NativeApiClient create(ComputerDetails computer, String uniqueId) throws IOException;
        }

        final MutableLiveData<Long> changed = new MutableLiveData<>(0L);
        final MutableLiveData<Long> downloadProgressChanged = new MutableLiveData<>(0L);
        final MutableLiveData<ShareRequest> shareEvent = new MutableLiveData<>();
        final MutableLiveData<String> toastEvent = new MutableLiveData<>();

        private final ExecutorService executor = Executors.newSingleThreadExecutor();
        private final Handler main = new Handler(Looper.getMainLooper());
        private boolean cleared;
        private int generation;
        private long downloadSeq;

        boolean initialized;
        boolean loaded;
        boolean loading;
        boolean canDelete;
        ComputerDetails computer;
        String uniqueId;
        final List<NativeDvrClips.Clip> clips = new ArrayList<>();
        String nextCursor;
        long quotaUsedBytes;
        long quotaLimitBytes;
        String error;
        String activeDownloadClipId;
        String activeDownloadTitle;
        long activeDownloadDoneBytes;
        long activeDownloadTotalBytes;
        boolean activeDownloadCancelling;
        private volatile CancellationBox activeDownloadCancel;
        String deletingId;
        ClientFactory clientFactory = this::defaultClient;

        private static final class CancellationBox {
            private final Application application;
            private final Object lock = new Object();
            private boolean cancelled;
            private NativeApiTransport.DvrDownloadHandle handle;
            private Uri pendingPublication;

            CancellationBox(Application application) {
                this.application = application;
            }

            // The worker owns the URI until it is handed to this box. Only cancellation
            // or the main-thread acknowledgement can take it out again.
            void published(Uri uri) {
                synchronized (lock) {
                    handle = null;
                    if (!cancelled) {
                        pendingPublication = uri;
                        return;
                    }
                }
                discard(uri);
            }

            boolean acknowledge() {
                synchronized (lock) {
                    if (pendingPublication == null) return false;
                    pendingPublication = null;
                    return true;
                }
            }

            private void discard(Uri uri) {
                Thread cleanup = new Thread(() -> DvrClipsStorage.deleteQuietly(application, uri),
                        "nightjar-dvr-cleanup");
                cleanup.setDaemon(true);
                cleanup.start();
            }

            void attach(NativeApiTransport.DvrDownloadHandle next) {
                boolean cancelNow;
                synchronized (lock) {
                    handle = next;
                    cancelNow = cancelled;
                }
                if (cancelNow && next != null) {
                    next.cancel();
                }
            }

            void cancel() {
                NativeApiTransport.DvrDownloadHandle current;
                Uri unclaimed;
                synchronized (lock) {
                    cancelled = true;
                    current = handle;
                    unclaimed = pendingPublication;
                    pendingPublication = null;
                }
                if (unclaimed != null) discard(unclaimed);
                if (current != null) {
                    current.cancel();
                }
            }

            boolean isCancelled() {
                synchronized (lock) {
                    return cancelled;
                }
            }
        }

        public ClipsWork(Application application) {
            super(application);
        }

        void startFromService(String uuid, ComputerManagerService.ComputerManagerBinder binder) {
            if (initialized || loading || cleared || executor.isShutdown()) return;
            if (uuid == null || uuid.isEmpty() || binder == null) {
                fail(getApplication().getString(R.string.folders_pair_first));
                return;
            }
            initialized = true;
            loading = true;
            error = null;
            int current = ++generation;
            notifyChanged();
            executor.execute(() -> {
                ComputerDetails saved = binder.getComputer(uuid);
                if (saved == null || saved.serverCert == null) {
                    main.post(() -> {
                        if (cleared || current != generation) return;
                        loading = false;
                        fail(getApplication().getString(R.string.folders_pair_first));
                    });
                    return;
                }
                ComputerDetails copy = new ComputerDetails(saved);
                String uid = binder.getUniqueId();
                main.post(() -> {
                    if (cleared || current != generation) return;
                    loading = false;
                    start(copy, uid);
                });
            });
        }

        /** Starts loading clips for {@code computer}; also used directly by JVM unit tests. */
        void start(ComputerDetails computer, String uniqueId) {
            this.computer = computer;
            this.uniqueId = uniqueId;
            this.initialized = true;
            reload();
        }

        void reload() {
            if (computer == null || cleared || executor.isShutdown()) return;
            loading = true;
            error = null;
            int current = ++generation;
            notifyChanged();
            ComputerDetails target = computer;
            String uid = uniqueId;
            executor.execute(() -> {
                try {
                    NativeApiClient client = clientFactory.create(target, uid);
                    boolean hostControl = false;
                    try {
                        NativeCapabilities caps = client.capabilities();
                        hostControl = caps.hostControl;
                    } catch (NativeApiException | RuntimeException ignored) {
                        // Fall back cleanly: Delete stays gated off unless host control is confirmed.
                    }
                    NativeDvrClips.ClipPage page = client.dvrClips(PAGE_LIMIT, null);
                    boolean allowDelete = hostControl;
                    main.post(() -> {
                        if (cleared || current != generation) return;
                        loading = false;
                        loaded = true;
                        canDelete = allowDelete;
                        clips.clear();
                        clips.addAll(page.clips);
                        nextCursor = page.nextCursor;
                        quotaUsedBytes = page.quotaUsedBytes;
                        quotaLimitBytes = page.quotaLimitBytes;
                        error = null;
                        notifyChanged();
                    });
                } catch (IOException | NativeApiException | RuntimeException e) {
                    String msg = e.getMessage() != null ? e.getMessage() : "";
                    main.post(() -> {
                        if (cleared || current != generation) return;
                        loading = false;
                        fail(getApplication().getString(R.string.dvr_clips_failed, msg));
                    });
                }
            });
        }

        void loadMore() {
            if (computer == null || nextCursor == null || loading || cleared || executor.isShutdown()) return;
            loading = true;
            error = null;
            int current = ++generation;
            String cursor = nextCursor;
            notifyChanged();
            ComputerDetails target = computer;
            String uid = uniqueId;
            executor.execute(() -> {
                try {
                    NativeApiClient client = clientFactory.create(target, uid);
                    NativeDvrClips.ClipPage page = client.dvrClips(PAGE_LIMIT, cursor);
                    main.post(() -> {
                        if (cleared || current != generation) return;
                        loading = false;
                        clips.addAll(page.clips);
                        nextCursor = page.nextCursor;
                        quotaUsedBytes = page.quotaUsedBytes;
                        quotaLimitBytes = page.quotaLimitBytes;
                        notifyChanged();
                    });
                } catch (IOException | NativeApiException | RuntimeException e) {
                    String msg = e.getMessage() != null ? e.getMessage() : "";
                    main.post(() -> {
                        if (cleared || current != generation) return;
                        loading = false;
                        fail(getApplication().getString(R.string.dvr_clips_failed, msg));
                    });
                }
            });
        }

        void cancelDownload() {
            if (activeDownloadTitle == null || activeDownloadCancelling) {
                return;
            }
            activeDownloadCancelling = true;
            CancellationBox box = activeDownloadCancel;
            if (box != null) {
                box.cancel();
            }
            notifyChanged();
        }

        void downloadClip(NativeDvrClips.Clip clip, boolean shareAfterSave) {
            if (computer == null || clip == null || activeDownloadTitle != null || cleared || executor.isShutdown()) {
                return;
            }
            activeDownloadClipId = clip.id;
            activeDownloadTitle = clip.displayTitle();
            activeDownloadDoneBytes = 0L;
            activeDownloadTotalBytes = Math.max(0L, clip.sizeBytes);
            activeDownloadCancelling = false;
            CancellationBox cancelBox = new CancellationBox(getApplication());
            activeDownloadCancel = cancelBox;
            long seq = ++downloadSeq;
            error = null;
            notifyChanged();
            ComputerDetails target = computer;
            String uid = uniqueId;
            executor.execute(() -> {
                File temp = null;
                NativeApiTransport.DvrDownloadHandle handle = null;
                boolean downloadStarted = false;
                try {
                    NativeApiClient client = clientFactory.create(target, uid);
                    if (cancelBox.isCancelled()) {
                        throw new NativeApiException(NativeApiException.Kind.CANCELLED, "Download cancelled");
                    }
                    temp = DvrClipsStorage.createStagingFile(getApplication(), clip.id);
                    handle = client.createDvrDownloadHandle();
                    cancelBox.attach(handle);
                    if (cancelBox.isCancelled()) {
                        throw new NativeApiException(NativeApiException.Kind.CANCELLED, "Download cancelled");
                    }
                    downloadStarted = true;
                    client.downloadDvrClip(clip.id, temp.getAbsolutePath(), handle, (done, total) ->
                            main.post(() -> {
                                if (cleared || seq != downloadSeq || activeDownloadTitle == null) return;
                                activeDownloadDoneBytes = Math.max(0L, done);
                                if (total > 0L) {
                                    activeDownloadTotalBytes = total;
                                }
                                notifyProgressChanged();
                            }));
                    if (cancelBox.isCancelled()) {
                        throw new NativeApiException(NativeApiException.Kind.CANCELLED, "Download cancelled");
                    }
                    String filename = clip.suggestedFilename();
                    Uri savedUri = DvrClipsStorage.saveMp4ToMovies(getApplication(), temp, filename,
                            cancelBox::isCancelled);
                    cancelBox.published(savedUri);
                    if (!main.post(() -> {
                        if (cleared || seq != downloadSeq) {
                            cancelBox.cancel();
                            return;
                        }
                        boolean accepted = cancelBox.acknowledge();
                        clearActiveDownloadState();
                        if (!accepted) {
                            toastEvent.setValue(getApplication().getString(R.string.dvr_clips_download_cancelled));
                        } else {
                            toastEvent.setValue(getApplication().getString(R.string.dvr_clips_saved, filename));
                            if (shareAfterSave) {
                                shareEvent.setValue(new ShareRequest(savedUri, clip.displayTitle()));
                            }
                        }
                        notifyChanged();
                    })) {
                        cancelBox.cancel();
                    }
                } catch (IOException | NativeApiException | RuntimeException e) {
                    boolean wasCancelled = cancelBox.isCancelled()
                            || e instanceof CancellationException
                            || (e instanceof NativeApiException
                            && ((NativeApiException) e).getKind() == NativeApiException.Kind.CANCELLED);
                    String msg = e.getMessage() != null ? e.getMessage() : "";
                    if (!wasCancelled) {
                        LimeLog.warning("DVR clip download failed: " + msg);
                    }
                    main.post(() -> {
                        if (cleared || seq != downloadSeq) return;
                        clearActiveDownloadState();
                        if (wasCancelled) {
                            toastEvent.setValue(getApplication().getString(R.string.dvr_clips_download_cancelled));
                        } else {
                            error = getApplication().getString(R.string.dvr_clips_download_failed, msg);
                        }
                        notifyChanged();
                    });
                } finally {
                    if (handle != null && !downloadStarted) {
                        handle.cancel();
                    }
                    if (temp != null && temp.exists() && !temp.delete()) {
                        LimeLog.warning("Could not remove temp clip file: " + temp.getAbsolutePath());
                    }
                }
            });
        }

        private void clearActiveDownloadState() {
            activeDownloadClipId = null;
            activeDownloadTitle = null;
            activeDownloadDoneBytes = 0L;
            activeDownloadTotalBytes = 0L;
            activeDownloadCancelling = false;
            activeDownloadCancel = null;
        }

        void deleteClip(NativeDvrClips.Clip clip) {
            if (computer == null || clip == null || !canDelete || deletingId != null
                    || cleared || executor.isShutdown()) {
                return;
            }
            deletingId = clip.id;
            error = null;
            notifyChanged();
            ComputerDetails target = computer;
            String uid = uniqueId;
            executor.execute(() -> {
                try {
                    NativeApiClient client = clientFactory.create(target, uid);
                    client.deleteDvrClip(clip.id);
                    main.post(() -> {
                        if (cleared) return;
                        deletingId = null;
                        clips.removeIf(item -> item.id.equals(clip.id));
                        quotaUsedBytes = Math.max(0L, quotaUsedBytes - clip.sizeBytes);
                        toastEvent.setValue(getApplication().getString(R.string.dvr_clips_deleted));
                        notifyChanged();
                    });
                } catch (IOException | NativeApiException | RuntimeException e) {
                    String msg = (e instanceof NativeApiException
                            && "host_control_required".equals(((NativeApiException) e).getCode()))
                            ? getApplication().getString(R.string.dvr_clips_delete_permission)
                            : getApplication().getString(R.string.dvr_clips_delete_failed,
                                    e.getMessage() != null ? e.getMessage() : "");
                    main.post(() -> {
                        if (cleared) return;
                        deletingId = null;
                        if (e instanceof NativeApiException
                                && "host_control_required".equals(((NativeApiException) e).getCode())) {
                            canDelete = false;
                        }
                        error = msg;
                        notifyChanged();
                    });
                }
            });
        }

        void fail(String message) {
            error = message;
            notifyChanged();
        }

        private NativeApiClient defaultClient(ComputerDetails target, String uid) throws IOException {
            HostEndpoint endpoint = HostEndpoint.of(target, uid, PlatformBinding.getCryptoProvider(getApplication()));
            if (endpoint == null) {
                throw new IOException(getApplication().getString(R.string.folders_pair_first));
            }
            return new NativeApiClient(new JniNativeApiTransport(), endpoint);
        }

        private void notifyChanged() {
            Long value = changed.getValue();
            changed.setValue(value == null ? 1L : value + 1L);
        }

        private void notifyProgressChanged() {
            Long value = downloadProgressChanged.getValue();
            downloadProgressChanged.setValue(value == null ? 1L : value + 1L);
        }

        @Override
        protected void onCleared() {
            cleared = true;
            CancellationBox box = activeDownloadCancel;
            if (box != null) {
                box.cancel();
            }
            executor.shutdownNow();
            super.onCleared();
        }
    }
}
