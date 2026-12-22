package com.limelight.console;

import android.app.Activity;
import android.graphics.Bitmap;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;

import androidx.core.content.ContextCompat;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.AppTheme;
import com.limelight.ui.BackdropView;
import com.limelight.ui.HeroStageView;
import com.limelight.ui.Motion;
import com.limelight.ui.NoArtTile;
import com.limelight.ui.ViewportScaler;

import java.util.function.Function;
import java.util.function.Supplier;

/** TV follows the game in focus. Phones and handhelds bind the picture directly inside the card. */
final class HomeHeroStage {
    static final int GAME = R.id.hero_title;
    private final Activity activity;
    private final BackdropView backdrop;
    private final HeroStageView stage;
    private final boolean artworkEnabled;
    private final Function<String, ComputerDetails> hosts;
    private final Supplier<CoverLoaders> covers;
    private HomeModel.GameCard wanted;
    private String clearedKey;

    HomeHeroStage(Activity activity, BackdropView backdrop, int canvas,
                  Function<String, ComputerDetails> hosts, Supplier<CoverLoaders> covers) {
        this.activity = activity;
        this.backdrop = backdrop;
        this.hosts = hosts;
        this.covers = covers;
        stage = new HeroStageView(activity);
        artworkEnabled = AppTheme.isHomeArtworkEnabled(activity);
        stage.setArtSuppressed(!artworkEnabled);
        stage.setCanvasColor(canvas);
        stage.setHeroShare(ViewportScaler.of(activity, false).heroHeight);
        backdrop.addView(stage, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        stage.setInk(ContextCompat.getColor(activity, R.color.nj_color_label));
        if (!artworkEnabled) {
            stage.setVisibility(View.INVISIBLE);
            return;
        }
        backdrop.setCoverListener((key, cover, animate) -> {
            HomeModel.GameCard card = wanted;
            if (card != null && key.equals(HomeAmbience.gameKey(card.hostUuid, card.appId, card.title))) {
                applyWanted();
            }
        });
    }

    /** Invalidate late arrivals immediately. Only the backdrop's settled focus starts a TV hero lookup. */
    void tvFocus(HomeModel.GameCard card) {
        wanted = card;
        if (card == null) {
            clearedKey = null;
            stage.show(null, stage.isShown() && !Motion.reduced(activity));
        }
    }

    private void applyWanted() {
        if (!artworkEnabled) return;
        HomeModel.GameCard card = wanted;
        if (card == null) return;
        CoverLoaders loaders = covers.get();
        ComputerDetails rawHost = hosts.apply(card.hostUuid);
        ComputerDetails host = CoverLoaders.coverHost(rawHost, card.source);
        NvApp app = CoverLoaders.appOf(card.title, card.appId, card.source);
        Bitmap heroArt = loaders == null ? null : loaders.heroArt().peek(rawHost, app, card.source);
        Bitmap cover = heroArt != null ? heroArt : (loaders == null ? null : loaders.peek(host, app));
        boolean animate = stage.isShown() && !Motion.reduced(activity);
        if (heroArt == null && loaders != null) {
            final String targetKey = card.key;
            loaders.heroArt().load(rawHost, app, card.source, ready -> {
                if (wanted != null && wanted.key.equals(targetKey) && ready != null) {
                    clearedKey = null;
                    stage.show(ready, stage.isShown() && !Motion.reduced(activity));
                }
            });
        }
        // A portrait cover never takes the sharp stage: the hero art on its way may still be
        // wide, and until then the backdrop's wash carries the game.
        if (cover != null && heroArt == null && !HeroStageView.sharpEnough(cover)) cover = null;
        if (cover == null) {
            if (loaders == null || !loaders.lacksArt(host, app)) {
                // Still loading: another game's picture does not stay behind this one's name.
                if (!card.key.equals(clearedKey)) {
                    clearedKey = card.key;
                    stage.show(null, animate);
                }
                return;
            }
            cover = NoArtTile.ambientSource(activity, card.title);
        }
        clearedKey = null;
        stage.show(cover, animate);
    }

    /** The screen is going away. */
    void destroy() {
        wanted = null;
        clearedKey = null;
        backdrop.setCoverListener(null);
    }
}
