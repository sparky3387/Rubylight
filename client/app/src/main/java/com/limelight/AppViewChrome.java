package com.limelight;

import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.AbsListView;
import android.widget.TextView;

import androidx.appcompat.widget.SearchView;

import com.limelight.computers.GameAction;
import com.limelight.console.HomeDestinations;
import com.limelight.console.HomeHints;
import com.limelight.console.HomeSettings;
import com.limelight.console.HomeView;
import com.limelight.console.HomeViewSheet;
import com.limelight.console.LibraryRecovery;
import com.limelight.console.PageChrome;
import com.limelight.grid.AppGridAdapter;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.ActionSheet;
import com.limelight.ui.AdaptiveGridView;
import com.limelight.ui.AppTheme;
import com.limelight.ui.GlassButton;
import com.limelight.ui.GlassForm;
import com.limelight.ui.GlassHost;
import com.limelight.ui.InputSource;
import com.limelight.ui.LibraryAmbience;
import com.limelight.ui.ShellBar;
import com.limelight.ui.ShellFocus;

/**
 * The header, search, options, game selection and recovery actions for one PC’s library.
 */
final class AppViewChrome {
    private final AppView view;

    private LibraryAmbience ambience;
    private SearchView librarySearch;
    private boolean searchOpen;
    private ActionSheet libraryMenu;
    private LibraryRecovery recovery;
    private HomeDestinations destinations;
    private PageChrome chrome;
    private InputSource hintSource;
    private int hintVendor;
    /** What the grid keeps free, as the chrome leaves it: start, end, foot. */
    private int gridStart, gridEnd, gridFoot;
    private int safeBottom, safeRight, safeLeft;
    private int lastTvFocusDownId;

    AppViewChrome(AppView view) {
        this.view = view;
    }

    void bindSearch() {
        librarySearch = view.findViewById(R.id.library_search);
        librarySearch.setOnQueryTextListener(new SearchView.OnQueryTextListener() {
            @Override public boolean onQueryTextSubmit(String query) {
                librarySearch.clearFocus();
                View grid = view.findViewById(R.id.fragmentView);
                if (grid != null) grid.requestFocus();
                return true;
            }
            @Override public boolean onQueryTextChange(String query) {
                view.searchQuery = query;
                if (view.appGridAdapter != null) view.appGridAdapter.setSearchQuery(query);
                view.updateLibraryState();
                return true;
            }
        });
    }

    void restoreSearchState(Bundle savedInstanceState) {
        librarySearch.setQuery(view.searchQuery, false);
        showSearch(savedInstanceState.getBoolean("librarySearchVisible"));
        librarySearch.clearFocus();
    }

    void saveSearchState(Bundle state) {
        state.putBoolean("librarySearchVisible", searchOpen);
    }

    void onResume() {
        destinations.resume(view.getIntent().getBooleanExtra(AppView.SHOW_HIDDEN_APPS_EXTRA, false)
                || librarySearch.getVisibility() == View.VISIBLE);
    }

    void updateDestinations() {
        destinations.refresh();
    }

    private void destinationChanged() {
        boolean work = destinations.showingWork();
        if (work && librarySearch != null) librarySearch.clearFocus();
        placeSearch();
        view.findViewById(R.id.library_content).setVisibility(work ? View.INVISIBLE : View.VISIBLE);
        view.findViewById(R.id.library_games_header).setVisibility(work ? View.GONE : View.VISIBLE);
        View grid = view.findViewById(R.id.fragmentView);
        if (grid != null && GlassForm.of(view) == GlassForm.PHONE) {
            grid.setNextFocusUpId(destinations.available() ? R.id.home_games : R.id.library_back);
        }
        updateLibraryState();
    }

    void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        if (destinations != null) {
            destinations.onRequestPermissionsResult(requestCode, permissions, grantResults);
        }
    }

    void onPause() {
        destinations.pause();
        if (libraryMenu != null) libraryMenu.dismiss();
    }

    void onDestroy() {
        if (libraryMenu != null) {
            if (libraryMenu.isShowing()) libraryMenu.dismiss();
            libraryMenu = null;
        }
        if (chrome != null) chrome.stop();
    }

    /** The grid stands under the chrome and above the shell. */
    void setUpChrome() {
        recovery = view.findViewById(R.id.library_recovery);
        destinations = new HomeDestinations(view, () -> view.managerBinder == null ? null : view.computer,
                this::destinationChanged, new HomeDestinations.Actions() {
            @Override public boolean canOpenDetails(ComputerDetails pc) {
                return pc != null;
            }
            @Override public void openDetails(ComputerDetails pc) {
                showLibraryOptions();
            }
            @Override public void recheck(ComputerDetails pc) {
                if (view.managerBinder != null && pc != null) {
                    view.managerBinder.invalidateStateForComputer(pc.uuid);
                }
                view.pollLibraryNow();
            }
            @Override public boolean canOpenPcs() {
                return true;
            }
            @Override public void openPcs(ComputerDetails pc) {
                openPcList();
            }
        });
        GlassHost host = view.findViewById(R.id.glass_host);
        GlassForm form = GlassForm.of(view);
        View back = view.findViewById(R.id.library_back);
        View search = view.findViewById(R.id.library_search_button);
        View options = view.findViewById(R.id.library_options);
        back.setOnClickListener(v -> navigateBack());
        View refresh = view.findViewById(R.id.library_refresh);
        refresh.setOnClickListener(v -> view.refreshLibrary());
        for (View control : new View[] {back, search, options, refresh}) {
            androidx.appcompat.widget.TooltipCompat.setTooltipText(control, control.getContentDescription());
        }
        // The header already names this PC. Lead the recovery panel with the actual problem.
        recovery.findViewById(R.id.console_empty_title).setVisibility(View.GONE);
        TextView status = recovery.findViewById(R.id.app_list_status);
        status.setTextAppearance(R.style.TextAppearance_Nightjar_Glass_Section);
        androidx.core.view.ViewCompat.setAccessibilityHeading(status, true);
        search.setOnClickListener(v -> openLibrarySearch());
        options.setOnClickListener(v -> showLibraryOptions());
        ((TextView) view.findViewById(R.id.library_pc_name)).setText(view.getIntent().getStringExtra(AppView.NAME_EXTRA));
        showDot(view.findViewById(R.id.library_resume_dot), true);
        showPcState(false);
        if (form == GlassForm.TELEVISION) {
            int height = Math.round(72 * view.getResources().getDisplayMetrics().density);
            for (View button : new View[] {back, search, options, refresh}) {
                button.getLayoutParams().width = button.getLayoutParams().height = height;
            }
            TextView retry = view.findViewById(R.id.library_retry_banner);
            retry.setMinHeight(height);
            retry.setMinimumHeight(height);
        }
        view.findViewById(R.id.library_resume_button).setOnClickListener(v -> {
            AppView.AppObject running = view.runningApp();
            if (running != null) view.play(running, v);
        });
        TextView title = view.findViewById(R.id.library_focus_title);
        TextView line = view.findViewById(R.id.library_focus_status);
        // Keep a constant minimum height across keycap/non-keycap states even at 2.0x font scale so input switches never jump the grid.
        int hintMinHeight = Math.max(
                view.getResources().getDimensionPixelSize(R.dimen.library_hint_height),
                (int) Math.ceil(line.getPaint().getTextSize() * 1.72f)
                        + Math.round(4 * view.getResources().getDisplayMetrics().density));
        line.setMinimumHeight(hintMinHeight);
        if (form == GlassForm.PHONE) {
            // The keys' line floats over the foot, for a phone with a pad in hand.
            ((android.view.ViewGroup) line.getParent()).removeView(line);
            host.addView(line, new android.widget.FrameLayout.LayoutParams(android.view.ViewGroup.LayoutParams.WRAP_CONTENT,
                    android.view.ViewGroup.LayoutParams.WRAP_CONTENT, android.view.Gravity.BOTTOM | android.view.Gravity.CENTER_HORIZONTAL));
        } else {
            // The tabs lead the row and name the page; there is no way back that they do not offer.
            back.setVisibility(View.GONE);
            ((android.widget.LinearLayout) view.findViewById(R.id.library_identity))
                    .setGravity(android.view.Gravity.CENTER_VERTICAL | android.view.Gravity.END);
            line.setVisibility(View.VISIBLE);
            ((android.widget.LinearLayout.LayoutParams) title.getLayoutParams()).topMargin =
                    Math.round(view.getResources().getDisplayMetrics().density * (form == GlassForm.TELEVISION ? 16 : 10));
            title.forceHasOverlappingRendering(false);
            if (form == GlassForm.HANDHELD) {
                // Alone at the foot, it is as wide as what it says.
                android.widget.FrameLayout.LayoutParams place = (android.widget.FrameLayout.LayoutParams) view.findViewById(R.id.library_resume).getLayoutParams();
                place.gravity = android.view.Gravity.BOTTOM | android.view.Gravity.END;
                place.width = Math.round(view.getResources().getDisplayMetrics().density * 320);
            }
        }
        // Before the chrome, which styles the tabs: installing them again would undo that.
        ShellBar.install(view, ShellBar.Destination.PCS);
        // Last: the chrome reports the safe area at once, and that needs everything in its place.
        chrome = new PageChrome(view, host, R.id.library_tabs, R.id.library_top_row, R.id.library_bottom_row, R.id.library_foot_fade, this::layOutUnderChrome);
        if (form != GlassForm.PHONE) {
            ShellBar.linkTopRow(view, R.id.library_options, R.id.library_search_button);
            if (form == GlassForm.TELEVISION) {
                // Match Home's tab position. A 72 dp hit area extends below the 40 dp toolbar.
                ((android.widget.LinearLayout.LayoutParams) view.findViewById(R.id.library_tabs).getLayoutParams())
                        .gravity = android.view.Gravity.TOP;
                int extra = search.getLayoutParams().height - view.getResources().getDimensionPixelSize(R.dimen.glass_capsule);
                view.findViewById(R.id.library_identity).setPaddingRelative(
                        view.getResources().getDimensionPixelSize(R.dimen.space_s), 0,
                        view.getResources().getDimensionPixelSize(R.dimen.space_s), extra);
                for (View action : new View[] {back, search, options}) {
                    action.setPadding(0, 0, 0, extra);
                }
            }
        }
        // This page is inside PCs: its tab goes back to the list.
        view.findViewById(R.id.shell_pcs).setOnClickListener(v -> openPcList());
        view.findViewById(R.id.library_chrome).addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> placeGrid(b));
        hintSource = InputSource.last() != null ? InputSource.last() : form == GlassForm.TELEVISION
                ? (com.limelight.ui.StreamMenuHint.hasGamepad() ? InputSource.PAD : InputSource.REMOTE) : InputSource.NONE;
        host.getViewTreeObserver().addOnTouchModeChangeListener(touch -> {
            if (touch || hintSource != InputSource.NONE) return;
            onInput(InputSource.leavingTouch(com.limelight.ui.StreamMenuHint.hasGamepad(),
                    view.getResources().getConfiguration().keyboard == android.content.res.Configuration.KEYBOARD_QWERTY), 0);
        });
    }

    private void openPcList() {
        view.startActivity(HomeSettings.pcList(view).addFlags(android.content.Intent.FLAG_ACTIVITY_CLEAR_TOP
                | android.content.Intent.FLAG_ACTIVITY_SINGLE_TOP));
        view.finish();
    }

    private void showDot(View target, boolean ok) {
        android.graphics.drawable.GradientDrawable dot = new android.graphics.drawable.GradientDrawable();
        dot.setShape(android.graphics.drawable.GradientDrawable.OVAL);
        dot.setColor(ok ? com.google.android.material.color.MaterialColors.getColor(target, R.attr.glassOk)
                : androidx.core.content.ContextCompat.getColor(view, R.color.nj_color_label_secondary));
        target.setBackground(dot);
    }

    /** Keep the name and spoken connection state together. */
    void showPcState(boolean online) {
        showDot(view.findViewById(R.id.library_pc_dot), online);
        String name = view.computer == null ? null : view.computer.displayName();
        TextView pc = view.findViewById(R.id.library_pc_name);
        if (name != null && !name.contentEquals(pc.getText())) pc.setText(name);
        int state = online ? R.string.pc_status_online
                : view.computer != null && view.computer.state == ComputerDetails.State.OFFLINE
                ? R.string.pc_offline : R.string.pc_checking;
        androidx.core.view.ViewCompat.setStateDescription(pc, view.getString(state));
    }

    /** Lays the content out edge to edge, inside what the chrome and the window leave. */
    private void layOutUnderChrome(int left, int top, int right, int bottom) {
        GlassForm form = chrome != null ? chrome.form() : GlassForm.of(view);
        android.content.res.Resources res = view.getResources();
        float density = res.getDisplayMetrics().density;
        safeLeft = left;
        safeRight = right;
        safeBottom = bottom;
        View row = view.findViewById(R.id.library_top_row);
        if (form == GlassForm.PHONE) {
            int edge = res.getDimensionPixelSize(R.dimen.glass_edge);
            int inset = Math.round(4 * density);
            row.setPaddingRelative(left + inset, top + Math.round(8 * density), right + inset, 0);
            placeSummary(left + edge, right + edge);
            ViewGroup.MarginLayoutParams banner = (ViewGroup.MarginLayoutParams) view.findViewById(R.id.library_status_banner).getLayoutParams();
            banner.setMarginStart(left + edge);
            banner.setMarginEnd(right + edge);
            gridStart = left + edge;
            gridEnd = right + edge;
            view.findViewById(R.id.library_bottom_row).setPadding(left + res.getDimensionPixelSize(R.dimen.space_m), 0,
                    right + res.getDimensionPixelSize(R.dimen.space_m), bottom + res.getDimensionPixelSize(R.dimen.space_s));
            View fade = view.findViewById(R.id.library_foot_fade);
            android.view.ViewGroup.LayoutParams fadeSize = fade.getLayoutParams();
            fadeSize.height = res.getDimensionPixelSize(R.dimen.home_foot_fade) + bottom;
            fade.setLayoutParams(fadeSize);
        } else {
            boolean television = form == GlassForm.TELEVISION;
            int side = res.getDimensionPixelSize(R.dimen.shell_overscan_horizontal) + (television ? 0 : Math.round(24 * density));
            row.setPaddingRelative(left + side, television ? top : top + res.getDimensionPixelSize(R.dimen.space_m), right + side, 0);
            android.view.ViewGroup.MarginLayoutParams title = (android.view.ViewGroup.MarginLayoutParams) view.findViewById(R.id.library_focus_title).getLayoutParams();
            title.setMarginStart(left + side);
            title.setMarginEnd(right + side + Math.round(density * (television ? 300 : 200)));
            android.view.ViewGroup.MarginLayoutParams line = (android.view.ViewGroup.MarginLayoutParams) view.findViewById(R.id.library_focus_status).getLayoutParams();
            line.setMarginStart(left + side);
            line.setMarginEnd(right + side);
            placeSummary(left + side, right + side);
            android.view.ViewGroup.MarginLayoutParams statusBanner = (android.view.ViewGroup.MarginLayoutParams) view.findViewById(R.id.library_status_banner).getLayoutParams();
            statusBanner.setMarginStart(left + side);
            statusBanner.setMarginEnd(right + side);
            gridStart = left + side;
            gridEnd = right + side;
        }
        android.widget.FrameLayout.LayoutParams loading = (android.widget.FrameLayout.LayoutParams) view.findViewById(R.id.library_loading).getLayoutParams();
        loading.topMargin = top;
        int header = row.getPaddingTop() + view.findViewById(R.id.library_search_button).getLayoutParams().height
                + res.getDimensionPixelSize(R.dimen.shell_overscan_vertical);
        destinations.place(gridStart, header, gridEnd, bottom + (form == GlassForm.PHONE
                ? res.getDimensionPixelSize(R.dimen.nj_size_tab_bar_height) + res.getDimensionPixelSize(R.dimen.space_m)
                : res.getDimensionPixelSize(R.dimen.shell_overscan_vertical)));
        placeFoot();
    }

    private void placeSummary(int start, int end) {
        android.view.ViewGroup.MarginLayoutParams at = (android.view.ViewGroup.MarginLayoutParams) view.findViewById(R.id.library_summary).getLayoutParams();
        at.setMarginStart(start);
        at.setMarginEnd(end);
        View heading = view.findViewById(R.id.library_heading);
        int inset = GlassForm.of(view) == GlassForm.PHONE ? Math.round(12 * view.getResources().getDisplayMetrics().density) : 0;
        heading.setPaddingRelative(start, 0, end - inset, 0);
    }

    /** The capsule of the running game and the keys' line above the tabs, and what the grid keeps free under its last row. */
    private void placeFoot() {
        GlassForm form = chrome != null ? chrome.form() : GlassForm.of(view);
        android.content.res.Resources res = view.getResources();
        View resume = view.findViewById(R.id.library_resume);
        AppView.AppObject running = form == GlassForm.TELEVISION || destinations.showingWork()
                || view.computer == null || view.computer.state != ComputerDetails.State.ONLINE
                || view.managerBinder == null ? null : view.runningApp();
        int shown = running == null ? View.GONE : View.VISIBLE;
        if (resume.getVisibility() != shown) resume.setVisibility(shown);
        if (running != null) {
            TextView name = view.findViewById(R.id.library_resume_name);
            if (!running.app.getAppName().contentEquals(name.getText())) name.setText(running.app.getAppName());
        }
        int gap = res.getDimensionPixelSize(R.dimen.space_s);
        int side = res.getDimensionPixelSize(R.dimen.space_m);
        int capsule = running == null ? 0 : res.getDimensionPixelSize(R.dimen.library_resume_height) + gap;
        android.widget.FrameLayout.LayoutParams place = (android.widget.FrameLayout.LayoutParams) resume.getLayoutParams();
        int foot;
        if (form == GlassForm.PHONE) {
            int bar = safeBottom + gap + res.getDimensionPixelSize(R.dimen.nj_size_tab_bar_height);
            place.leftMargin = safeLeft + side;
            place.rightMargin = safeRight + side;
            place.bottomMargin = bar + gap;
            View line = view.findViewById(R.id.library_focus_status);
            // With nothing running the hint line floats over the foot on its own: the grid must
            // keep the line's whole height free, or it sits over the last row. A running game's
            // capsule already lifts the line, and the foot accounts for the capsule.
            int lineH = running == null ? Math.max(line.getHeight(), line.getMinimumHeight()) : 0;
            foot = bar + capsule + (running == null ? 3 * side + lineH : 2 * side);
            android.widget.FrameLayout.LayoutParams at = (android.widget.FrameLayout.LayoutParams) line.getLayoutParams();
            at.bottomMargin = bar + capsule + gap;
            line.setLayoutParams(at);
        } else {
            place.rightMargin = gridEnd;
            place.bottomMargin = safeBottom + side;
            foot = safeBottom + (running == null ? side : capsule + 2 * side);
            // A TV's focused poster grows and wears its ring: the grid keeps room for that and the overscan under its last
            // row, so it can scroll the card that far clear of the screen's edge.
            if (form == GlassForm.TELEVISION) {
                foot = Math.max(foot, safeBottom + res.getDimensionPixelSize(R.dimen.shell_overscan_vertical)
                        + Math.round(24 * res.getDisplayMetrics().density));
            }
        }
        resume.setLayoutParams(place);
        gridFoot = foot;
        placeRecovery(view.findViewById(R.id.library_chrome).getBottom());
        applyGridPadding();
    }

    private void placeRecovery(int chromeBottom) {
        int bottom = gridFoot;
        if (GlassForm.of(view) == GlassForm.PHONE && view.findViewById(R.id.library_resume).getVisibility() != View.VISIBLE) {
            // No grid hint is drawn over an empty list. Let large-text instructions use this space.
            bottom = safeBottom + view.getResources().getDimensionPixelSize(R.dimen.nj_size_tab_bar_height)
                    + view.getResources().getDimensionPixelSize(R.dimen.space_s);
        }
        recovery.place(safeLeft, chromeBottom, safeRight, bottom);
    }

    void applyGridPadding() {
        View grid = view.findViewById(R.id.fragmentView);
        if (grid == null) return;
        int top = view.getResources().getDimensionPixelSize(R.dimen.app_grid_top);
        if (grid.getPaddingStart() != gridStart || grid.getPaddingEnd() != gridEnd || grid.getPaddingTop() != top || grid.getPaddingBottom() != gridFoot) {
            grid.setPaddingRelative(gridStart, top, gridEnd, gridFoot);
        }
    }

    /** The grid starts where the chrome ends, which a search field opening moves. */
    private void placeGrid(int chromeBottom) {
        placeRecovery(chromeBottom);
        View frame = view.findViewById(R.id.appFragmentContainer);
        android.widget.FrameLayout.LayoutParams params = (android.widget.FrameLayout.LayoutParams) frame.getLayoutParams();
        if (params.topMargin == chromeBottom) return;
        params.topMargin = chromeBottom;
        // From a layout listener: on the next turn, or the request is lost in this pass.
        frame.post(() -> frame.setLayoutParams(params));
    }

    /** The last input names the keys on the line: on the next input, with no animation. */
    private void onInput(InputSource source, int vendor) {
        if (source == null) return;
        InputSource.remember(source);
        if (source == hintSource && vendor == hintVendor) return;
        hintSource = source;
        hintVendor = vendor;
        if (ambience != null) {
            ambience.refresh();
            if (GlassForm.of(view) != GlassForm.PHONE) updateWideHints();
        }
    }

    void onTouchEvent(MotionEvent event) {
        if (event.getActionMasked() == MotionEvent.ACTION_DOWN) onInput(InputSource.of(event), 0);
    }

    void onGenericMotionEvent(MotionEvent event) {
        onInput(InputSource.of(event), event.getDevice() == null ? 0 : event.getDevice().getVendorId());
    }

    private void updateWideHints() {
        boolean hints = hintSource != InputSource.NONE && view.libraryStatus == 0 && !destinations.showingWork()
                && view.appGridAdapter != null && view.appGridAdapter.getCount() > 0;
        view.findViewById(R.id.library_focus_status).setVisibility(hints ? View.VISIBLE : View.GONE);
    }

    boolean onKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN) onInput(InputSource.of(event), InputSource.vendorOf(event));
        if (destinations.downFromHeader(event, view.findViewById(R.id.library_top_row))) return true;
        View banner = view.findViewById(R.id.library_retry_banner);
        AbsListView grid = view.findViewById(R.id.fragmentView);
        View refresh = view.findViewById(R.id.library_refresh);
        if (refresh.isShown() && (ShellFocus.downFromTopRow(event, view.findViewById(R.id.library_search_button), refresh)
                || ShellFocus.downFromTopRow(event, view.findViewById(R.id.library_options), refresh)
                || ShellFocus.downFromTopRow(event, refresh, grid))) return true;
        if (ShellFocus.downFromTopRow(event, librarySearch, banner, grid, recovery.firstAction())) return true;
        if (banner.isShown() && grid != null) {
            if (ShellFocus.downFromTopRow(event, banner, grid)) return true;
            if (grid.hasFocus() && event.getAction() == KeyEvent.ACTION_DOWN && event.hasNoModifiers()
                    && event.getKeyCode() == KeyEvent.KEYCODE_DPAD_UP) {
                int columns = grid instanceof android.widget.GridView ? ((android.widget.GridView) grid).getNumColumns() : 1;
                if (grid.getSelectedItemPosition() < Math.max(1, columns) && banner.requestFocus()) return true;
            }
        }
        if (destinations.available() && !destinations.showingWork()
                && ShellFocus.downFromTopRow(event, destinations.tabs(), banner, grid, recovery.firstAction())) return true;
        // Up from the grid's first row goes to the current tab of the shell bar, as on Home; on a phone the tabs are at the foot.
        if (GlassForm.of(view) == GlassForm.PHONE) return false;
        if (ShellFocus.upToCurrentTab(view, event, recovery,
                view.findViewById(R.id.library_top_row))) return true;
        if (ShellFocus.upToCurrentTab(view, event, banner, view.findViewById(R.id.library_top_row))) return true;
        if (ShellFocus.upToCurrentTab(view, event, grid, view.findViewById(R.id.library_options),
                view.findViewById(R.id.library_search_button))) {
            return true;
        }
        return ShellFocus.downFromTopRow(event, view.findViewById(R.id.library_top_row),
                librarySearch, banner, grid, recovery.firstAction());
    }

    /** What the game in focus is, then what the keys do on it. What OK does is what a tap does: the word promises nothing else. */
    private CharSequence focusLine(AppView.AppObject app) {
        if (destinations.showingWork() || view.computer == null || view.computer.state != ComputerDetails.State.ONLINE) return "";
        AdaptiveGridView grid = view.findViewById(R.id.fragmentView);
        String options = view.getString(R.string.console_hint_options);
        if (grid != null && grid.isActionMarked()) {
            CharSequence hint = HomeHints.line(view, hintSource, hintVendor, options, null);
            return hint == null ? "" : hint;
        }
        NvApp.Control control = app.app.getControl();
        boolean launch = control == NvApp.Control.NONE && !app.isRunning || control == NvApp.Control.TERMINATE;
        boolean allowed = GameAction.accessProblem(view.computer, launch) == 0
                && view.computer.hasPermission(ComputerDetails.PERMISSION_LIST);
        int action = control == NvApp.Control.TERMINATE ? R.string.applist_menu_quit
                : control == NvApp.Control.RESUME || app.isRunning ? R.string.applist_menu_resume
                : control == NvApp.Control.NONE ? R.string.library_play : R.string.console_hint_open;
        int state = AppGridAdapter.stateWord(app);
        CharSequence keys = HomeHints.line(view, hintSource, hintVendor,
                allowed ? view.getString(action) : null, options);
        android.text.SpannableStringBuilder line = new android.text.SpannableStringBuilder();
        if (state != 0 && GlassForm.of(view) != GlassForm.PHONE) {
            line.append(view.getString(state));
            line.setSpan(new android.text.style.ForegroundColorSpan(com.google.android.material.color.MaterialColors.getColor(view.findViewById(R.id.library_focus_status), com.google.android.material.R.attr.colorOnSurfaceVariant)),
                    0, line.length(), android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        }
        if (keys != null) {
            if (line.length() > 0) line.append("    ");
            line.append(keys);
        }
        return line;
    }

    /** Follow the selection for D-pad hints only. The PC page keeps one opaque canvas,
     * even after a cover arrives or a search empties the grid. */
    void setUpAmbience() {
        GlassForm form = GlassForm.of(view);
        int canvas = form == GlassForm.TELEVISION ? AppTheme.tvCanvas(view)
                : com.google.android.material.color.MaterialColors.getColor(view.findViewById(R.id.glass_host), R.attr.glassCanvas);
        view.getWindow().setBackgroundDrawable(new ColorDrawable(canvas));
        ambience = new LibraryAmbience(null, form == GlassForm.PHONE ? null : view.findViewById(R.id.library_focus_title),
                view.findViewById(R.id.library_focus_status));
        ambience.setLine(this::focusLine);
    }

    /** The first time the grid holds games: a PC's cached list reaches the adapter before the grid exists, a fresh one after. */
    void playEnterOnce(View grid) {
        if (view.enterPlayed || !(grid instanceof AdaptiveGridView)) return;
        view.enterPlayed = true;
        ((AdaptiveGridView) grid).playEnter();
    }

    void updateLibraryState() {
        if (librarySearch == null) return;
        if (destinations.showingWork()) {
            view.findViewById(R.id.library_resume).setVisibility(View.GONE);
            view.findViewById(R.id.library_loading).setVisibility(View.GONE);
            view.findViewById(R.id.library_focus_status).setVisibility(View.GONE);
            return;
        }
        int visible = view.appGridAdapter == null ? 0 : view.appGridAdapter.getCount();
        GlassForm form = GlassForm.of(view);
        boolean rows = visible > 0 && view.appGridAdapter.showsRows();
        boolean heading = visible > 0 && (rows || form == GlassForm.PHONE)
                && librarySearch.getVisibility() != View.VISIBLE && !view.showHiddenApps
                && view.libraryStatus == 0 && !destinations.available();
        view.findViewById(R.id.library_heading).setVisibility(heading ? View.VISIBLE : View.GONE);
        if (heading) {
            TextView count = view.findViewById(R.id.library_count);
            count.setText(java.text.NumberFormat.getIntegerInstance().format(visible));
            count.setContentDescription(view.getString(R.string.console_host_games, visible));
        }
        if (form != GlassForm.PHONE) {
            view.findViewById(R.id.library_focus_title).setVisibility(visible > 0 && !rows ? View.VISIBLE : View.GONE);
            updateWideHints();
        }
        if (ambience != null) {
            if (visible == 0) {
                ambience.clear();
            } else {
                ambience.refresh();
                playEnterOnce(view.findViewById(R.id.fragmentView));
            }
        }
        placeFoot();
        view.findViewById(R.id.library_loading).setVisibility(view.loadingApps ? View.VISIBLE : View.GONE);
        String summary = view.appGridAdapter == null ? null
                : AppView.librarySummary(view.getResources(), view.searchQuery, view.showHiddenApps, visible, view.appGridAdapter.getLibraryCount());
        TextView summaryLine = view.findViewById(R.id.library_summary);
        if (summary == null) {
            summaryLine.setVisibility(View.GONE);
        } else {
            if (!summary.contentEquals(summaryLine.getText())) summaryLine.setText(summary);
            summaryLine.setVisibility(View.VISIBLE);
        }

        int message = view.libraryStatus;
        int action = R.string.library_retry;
        View.OnClickListener retry = v -> view.refreshLibrary();
        boolean localFilter = visible == 0 && view.appGridAdapter != null && !view.appGridAdapter.getAllApps().isEmpty();
        if (localFilter) {
            if (!view.searchQuery.trim().isEmpty()) {
                message = R.string.library_no_matches;
                action = R.string.library_clear_search;
                retry = v -> librarySearch.setQuery("", false);
            } else {
                message = R.string.library_all_hidden;
                action = R.string.library_show_hidden;
                retry = v -> view.setShowHiddenApps(true);
            }
        } else if (view.loadingApps && visible == 0) {
            message = R.string.library_loading;
        } else if (message == R.string.library_offline) {
            if (visible == 0) {
                message = R.string.console_pc_off_body;
                action = R.string.files_refresh;
            }
            if (view.canWake()) {
                action = R.string.console_empty_wake_pc;
                retry = v -> view.wakePc();
            }
        } else if (message == R.string.library_no_apps || message == R.string.applist_permission_required) {
            action = R.string.library_refresh;
        }
        // Keep saved tiles readable and selectable on every form, including phones.
        boolean inline = message != 0 && visible > 0;
        boolean offered = message != 0 && (!view.loadingApps || localFilter);
        GlassButton bannerRetry = view.findViewById(R.id.library_retry_banner);
        boolean returnToGrid = recovery.hasFocus() || bannerRetry.hasFocus() && !(inline && offered);
        view.findViewById(R.id.library_status_banner).setVisibility(inline ? View.VISIBLE : View.GONE);
        TextView bannerText = view.findViewById(R.id.app_list_status_banner);
        if (inline) bannerText.setText(message == R.string.library_offline && form != GlassForm.TELEVISION
                ? R.string.console_host_offline : message);
        View panel = view.findViewById(R.id.library_status_panel);
        int visibility = message == 0 || inline ? View.GONE : View.VISIBLE;
        if (panel.getVisibility() != visibility) {
            panel.setVisibility(visibility);
            if (visibility == View.VISIBLE) com.limelight.ui.Motion.arrive(panel);
        }
        String pc = ((TextView) view.findViewById(R.id.library_pc_name)).getText().toString();
        recovery.bind(pc, inline ? 0 : message, !inline && offered ? action : 0, retry,
                localFilter ? null : v -> openPcList(), null);
        if (!inline && offered && action == R.string.console_empty_wake_pc) {
            recovery.offerCheck(v -> view.refreshLibrary());
        }
        if (message == R.string.library_no_matches) {
            ((android.widget.ImageView) view.findViewById(R.id.library_state_icon)).setImageResource(R.drawable.ic_glass_search);
        }
        // A wide translated button can otherwise squeeze the instructions down to a single character.
        boolean compact = form == GlassForm.PHONE && (message != R.string.library_offline
                || view.getResources().getConfiguration().fontScale > 1.3f);
        bannerRetry.setText(compact ? "" : view.getString(action));
        bannerRetry.setContentDescription(compact ? view.getString(action) : null);
        bannerRetry.setIconResource(!compact ? 0 : action == R.string.console_empty_wake_pc
                ? R.drawable.ic_glass_power : R.drawable.ic_refresh);
        bannerRetry.setOnClickListener(retry);
        bannerRetry.setVisibility(inline && offered ? View.VISIBLE : View.GONE);
        // The line stands between the top row and the grid: Down reaches its Retry before the games.
        if (form == GlassForm.TELEVISION) {
            int down = inline && offered ? R.id.library_retry_banner
                    : visible == 0 && message != 0 ? recovery.firstAction().getId() : R.id.fragmentView;
            if (down != lastTvFocusDownId) {
                lastTvFocusDownId = down;
                for (int id : new int[] {R.id.library_back, R.id.library_options, R.id.library_search_button}) {
                    View top = view.findViewById(id);
                    if (top != null) top.setNextFocusDownId(down);
                }
                ShellFocus.setTabsNextFocusDown(view, down);
                bannerRetry.setNextFocusDownId(R.id.fragmentView);
            }
        }
        // An empty grid has nothing for a remote to land on: what can be done about it takes the focus.
        View focused = view.getCurrentFocus();
        if (!recovery.isInTouchMode() && !librarySearch.hasFocus()) {
            if (returnToGrid && visible > 0) {
                View grid = view.findViewById(R.id.fragmentView);
                if (grid != null) grid.requestFocus();
            } else if (offered && visible == 0 && (focused == null || focused.getId() == R.id.fragmentView)) {
                recovery.firstAction().requestFocus();
            }
        }
    }

    void openLibrarySearch() {
        destinations.searchGames();
        showSearch(true);
        librarySearch.setIconified(false);
        librarySearch.requestFocus();
    }

    private void showSearch(boolean open) {
        searchOpen = open;
        placeSearch();
        updateLibraryState();
    }

    private void placeSearch() {
        if (librarySearch == null) return;
        boolean open = searchOpen && !destinations.showingWork();
        librarySearch.setVisibility(open ? View.VISIBLE : View.GONE);
        view.findViewById(R.id.library_identity).setVisibility(open ? View.GONE : View.VISIBLE);
        view.findViewById(R.id.library_search_button).setVisibility(open ? View.GONE : View.VISIBLE);
        if (GlassForm.of(view) != GlassForm.PHONE) {
            // An empty search field has no clear button. A touch user still needs a way out.
            view.findViewById(R.id.library_back).setVisibility(open ? View.VISIBLE : View.GONE);
            if (open) ShellBar.linkTopRow(view, R.id.library_back, androidx.appcompat.R.id.search_src_text, R.id.library_options);
            else ShellBar.linkTopRow(view, R.id.library_options, R.id.library_search_button);
        }
    }

    private void showLibraryOptions() {
        if (libraryMenu != null) return;
        ActionSheet sheet = new ActionSheet(view, view.getString(R.string.library_options));
        libraryMenu = sheet;
        if (!view.findViewById(R.id.library_refresh).isShown()) {
            sheet.addAction(R.drawable.ic_refresh, view.getString(R.string.library_refresh)).setOnClickListener(v -> {
                sheet.dismiss();
                view.refreshLibrary();
            });
        }
        sheet.addAction(view.showHiddenApps ? R.drawable.ic_visibility_off : R.drawable.ic_visibility,
                view.getString(view.showHiddenApps ? R.string.library_hide_hidden : R.string.library_show_hidden)).setOnClickListener(v -> {
            sheet.dismiss();
            view.setShowHiddenApps(!view.showHiddenApps);
        });
        // The sort chosen for Home orders this list too, and can be changed from here.
        sheet.addSection(R.string.home_view_sort);
        HomeView[] chosen = {view.librarySort()};
        HomeViewSheet.addSortChoices(view, sheet, null, () -> chosen[0], next -> {
            chosen[0] = next;
            view.setLibrarySort(next);
        }, view.appGridAdapter != null && view.appGridAdapter.hasPlaytime());
        sheet.setOnDismissListener(dialog -> libraryMenu = null);
        sheet.show();
    }

    void navigateBack() {
        View grid = view.findViewById(R.id.fragmentView);
        if (grid instanceof com.limelight.ui.AdaptiveGridView && ((com.limelight.ui.AdaptiveGridView) grid).clearMarkedAction()) {
            return;
        }
        if (!destinations.showingWork() && librarySearch != null && librarySearch.getVisibility() == View.VISIBLE) {
            librarySearch.setQuery("", false);
            librarySearch.clearFocus();
            showSearch(false);
            view.findViewById(R.id.library_search_button).requestFocus();
        } else {
            view.finish();
        }
    }

    void bindAmbience(AbsListView listView) {
        if (ambience == null) return;
        ambience.bind(listView, view.appGridAdapter);
        if (listView instanceof AdaptiveGridView) ((AdaptiveGridView) listView).setOnMarkChanged(ambience::refresh);
    }
}
