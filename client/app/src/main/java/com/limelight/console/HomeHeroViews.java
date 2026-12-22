package com.limelight.console;

import android.content.Context;
import android.view.KeyEvent;
import android.view.View;
import android.widget.ImageView;
import android.widget.TextView;

import androidx.recyclerview.widget.RecyclerView;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.ui.CoverCard;
import com.limelight.ui.InputSource;
import com.limelight.ui.Motion;

import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.Supplier;

/** Binds the active recent game and its actions to the phone carousel or landscape preview. */
abstract class HomeHeroViews {
    final MaterialButton play;
    final ConsoleHomeAdapter.Listener listener;
    final Context context;
    private final View item;
    private final TextView name;
    private final TextView line;
    HomeModel.GameCard game;

    HomeHeroViews(View root, ConsoleHomeAdapter.Listener listener) {
        this.item = root;
        this.name = root.findViewById(R.id.hero_title);
        this.line = root.findViewById(R.id.hero_line);
        this.play = root.findViewById(R.id.hero_play);
        this.listener = listener;
        this.context = root.getContext();
        if (play != null) {
            play.setOnLongClickListener(v -> {
                if (game != null) listener.onGameMenu(game);
                return game != null;
            });
            // The first key after a finger lands on Play, not on whatever comes first in the tree.
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O) play.setFocusedByDefault(true);
            play.setOnFocusChangeListener((v, focused) -> {
                if (focused && game != null) listener.onHeroShown(game);
                listener.onHeroFocus(focused ? "" : null);
            });
        }
    }

    /** Primary focus target inside this hero (Play button on wide layouts, active cover card on portrait phone). */
    View focusTarget() {
        return play;
    }

    /**
     * Updates the active hero game tag (and optional headline/metadata views on wide layouts).
     * {@code keepLine} keeps the line's place when there is nothing to say.
     */
    void name(HomeModel.GameCard card, boolean keepLine) {
        if (name != null) name.setText(card.title);
        if (line != null) {
            CharSequence said = wideLineOf(context, card, System.currentTimeMillis());
            line.setText(said);
            line.setVisibility(said != null && said.length() > 0 ? View.VISIBLE : keepLine ? View.INVISIBLE : View.GONE);
        }
        item.setTag(HomeHeroStage.GAME, card);
    }

    /** {@code animate}: the game changed under a press, so the new one comes in; a refresh just writes. */
    abstract void show(HomeHero hero, String key, boolean animate);

    /** A line of the panel: when it was last played, else where it is. */
    static CharSequence lineOf(Context context, HomeModel.GameCard card, long now) {
        if (card.lastPlayed != null && card.lastPlayed > 0) {
            // The host's time is in seconds.
            return PlayedWhen.of(context, card.lastPlayed * 1000L, now);
        }
        return ShelfAdapter.CardHolder.whereOf(context, card);
    }

    /** The store is already on the card as a glyph. Name the PC alongside the last session. */
    static CharSequence cardLineOf(Context context, HomeModel.GameCard card, long now) {
        CharSequence availability = ShelfAdapter.CardHolder.availabilityOf(context, card);
        if (availability != null) return availability;
        if (card.badge == HomeModel.Badge.RUNNING || card.badge == HomeModel.Badge.SUSPENDED) return card.hostName;
        CharSequence when = lineOf(context, card, now);
        if (card.lastPlayed == null || card.lastPlayed <= 0) return when;
        String pc = card.hostCount > 1 ? ShelfAdapter.CardHolder.whereOf(context, card) : card.hostName;
        return when + " · " + pc;
    }

    /** Concise single-line metadata for wide hero: store · last played (or host), avoiding floating chip clutter. */
    private static CharSequence wideLineOf(Context context, HomeModel.GameCard card, long now) {
        CharSequence when = lineOf(context, card, now);
        String store = card.storeName();
        if (store != null && !store.isEmpty() && when != null && when.length() > 0) {
            return store + " · " + when;
        }
        if (store != null && !store.isEmpty()) return store;
        return when;
    }

    static HomeHeroViews phone(View root, RecyclerView cards, ShelfLayoutManager layout, ShelfAdapter adapter,
                               ShelfAdapter.Env heroEnv, ConsoleHomeAdapter.Listener listener,
                               Consumer<HomeModel.GameCard> onActive) {
        return new Phone(root, cards, layout, adapter, heroEnv, listener, onActive);
    }

    static HomeHeroViews wide(View root, Context context, ConsoleHomeAdapter.Listener listener, Supplier<CoverLoaders> covers,
                              Function<String, ComputerDetails> hosts) {
        return new Wide(root, listener, covers, hosts);
    }

    private static final class Phone extends HomeHeroViews {
        private final RecyclerView cards;
        private final ShelfLayoutManager layout;
        private final ShelfAdapter adapter;
        private final ShelfAdapter.Env heroEnv;
        private final Consumer<HomeModel.GameCard> onActive;
        private HomeHero hero;

        Phone(View root, RecyclerView cards, ShelfLayoutManager layout, ShelfAdapter adapter,
              ShelfAdapter.Env heroEnv, ConsoleHomeAdapter.Listener listener, Consumer<HomeModel.GameCard> onActive) {
            super(root, listener);
            this.cards = cards;
            this.layout = layout;
            this.adapter = adapter;
            this.heroEnv = heroEnv;
            this.onActive = onActive;
        }

        @Override
        View focusTarget() {
            if (hero == null || game == null) return cards.getChildAt(0);
            int pos = hero.indexOf(game.key);
            RecyclerView.ViewHolder vh = cards.findViewHolderForAdapterPosition(pos);
            return vh != null ? vh.itemView : cards.getChildAt(0);
        }

        @Override
        void show(HomeHero next, String key, boolean animate) {
            HomeModel.GameCard before = game;
            hero = next;
            int position = next.indexOf(key);
            HomeModel.GameCard active = next.games.get(position);
            game = active;
            String prevKey = heroEnv.activeHeroKey;
            heroEnv.activeHeroKey = active.key;
            name(active, false);
            onActive.accept(active);
            if (!active.key.equals(prevKey)) {
                updateActiveOverlay(prevKey, active.key);
            }
            if (!animate && (before == null || !before.key.equals(active.key))) {
                listener.onHeroShown(active);
            }
            if (animate) {
                View target = layout.findViewByPosition(position);
                if (target == null) {
                    layout.scrollToPositionWithOffset(position, 0);
                } else if (!cards.isComputingLayout() && !target.isFocused()) {
                    // A tap on the glimpse of the next cover should bring its actions under the finger.
                    int left = target.getLeft() - cards.getPaddingLeft();
                    int right = target.getRight() - cards.getWidth() + cards.getPaddingRight();
                    int distance = left < 0 ? left : Math.max(0, right);
                    if (!Motion.canAnimate(context)) cards.scrollBy(distance, 0);
                    else cards.smoothScrollBy(distance, 0);
                }
            }
        }

        /**
         * Updates only the previous and newly active hero cards without calling synchronous
         * {@code notifyDataSetChanged()} inside focus/layout callbacks. Attached ViewHolders update
         * in place (preserving focus and springs); detached cached positions receive a deferred payload rebind.
         */
        private void updateActiveOverlay(String prevKey, String nextKey) {
            int oldPos = prevKey == null ? -1 : adapter.positionOfKey(prevKey);
            int newPos = adapter.positionOfKey(nextKey);
            boolean oldUpdated = bindVisibleHeroActive(oldPos);
            boolean newUpdated = newPos != oldPos && bindVisibleHeroActive(newPos);
            if ((oldPos >= 0 && !oldUpdated) || (newPos >= 0 && newPos != oldPos && !newUpdated)) {
                cards.post(() -> {
                    if (oldPos >= 0 && oldPos < adapter.getItemCount()) {
                        adapter.notifyItemChanged(oldPos, ShelfAdapter.PAYLOAD_ACTIVE_HERO);
                    }
                    if (newPos >= 0 && newPos != oldPos && newPos < adapter.getItemCount()) {
                        adapter.notifyItemChanged(newPos, ShelfAdapter.PAYLOAD_ACTIVE_HERO);
                    }
                });
            }
        }

        private boolean bindVisibleHeroActive(int pos) {
            if (pos < 0 || pos >= adapter.getItemCount()) return false;
            RecyclerView.ViewHolder vh = cards.findViewHolderForAdapterPosition(pos);
            if (!(vh instanceof ShelfAdapter.CardHolder)) return false;
            ShelfAdapter.Item item = adapter.item(pos);
            if (item == null || item.game == null) return false;
            ((ShelfAdapter.CardHolder) vh).bindHeroActive(item.game);
            return true;
        }
    }

    /** The hairlines between a panel's lines: from the covers' left edge to the panel's right, as a group's rows are. */
    static final class PanelLines extends RecyclerView.ItemDecoration {
        private final android.graphics.Paint line = new android.graphics.Paint();
        private final int start;

        PanelLines(Context context) {
            line.setColor(com.google.android.material.color.MaterialColors.getColor(context, R.attr.glassSeparator, 0));
            android.content.res.Resources res = context.getResources();
            line.setStrokeWidth(Math.max(1f, res.getDisplayMetrics().density * .75f));
            start = Math.round(12 * res.getDisplayMetrics().density);
        }

        @Override
        public void onDraw(android.graphics.Canvas canvas, RecyclerView parent, RecyclerView.State state) {
            boolean rtl = parent.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL;
            int count = parent.getChildCount();
            for (int i = 0; i < count; i++) {
                View row = parent.getChildAt(i);
                if (parent.getChildAdapterPosition(row) <= 0) continue;
                float y = row.getTop() + row.getTranslationY();
                canvas.drawLine(rtl ? 0 : start, y, rtl ? parent.getWidth() - start : parent.getWidth(), y, line);
            }
        }
    }

    private static final class Wide extends HomeHeroViews {
        private final CoverCard cover;
        private final ImageView image;
        private final ResumePlaceholder imageText;
        private final TextView stateChip;
        private final TextView storeChip;
        private final TextView title;
        private final MaterialButton favourite;
        private final MaterialButton quit;
        private final View panel;
        private final RecyclerView rows;
        private final Supplier<CoverLoaders> covers;
        private final Function<String, ComputerDetails> hosts;
        private String shownKey;

        Wide(View root, ConsoleHomeAdapter.Listener listener, Supplier<CoverLoaders> covers, Function<String, ComputerDetails> hosts) {
            super(root, listener);
            this.covers = covers;
            this.hosts = hosts;
            cover = root.findViewById(R.id.hero_cover);
            image = root.findViewById(R.id.hero_cover_image);
            imageText = root.findViewById(R.id.hero_cover_text);
            stateChip = root.findViewById(R.id.hero_chip_state);
            storeChip = root.findViewById(R.id.hero_chip_store);
            title = root.findViewById(R.id.hero_title);
            favourite = root.findViewById(R.id.hero_favourite);
            quit = root.findViewById(R.id.hero_quit);
            panel = root.findViewById(R.id.hero_panel);
            rows = root.findViewById(R.id.shelf_cards);
            cover.setFocusScale(1.015f);
            cover.setOnClickListener(v -> {
                if (game != null) listener.onGame(game);
            });
            cover.setOnLongClickListener(v -> {
                if (game != null) listener.onGameMenu(game);
                return game != null;
            });
            favourite.setOnClickListener(v -> {
                if (game != null) listener.onGameToggleFavourite(game);
            });
            quit.setOnClickListener(v -> {
                if (game != null) listener.onHeroQuit(game);
            });
            View.OnKeyListener more = (v, keyCode, event) -> {
                if (!InputSource.isMoreKey(event) && keyCode != KeyEvent.KEYCODE_BUTTON_X && keyCode != KeyEvent.KEYCODE_MENU) return false;
                if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled() && game != null) listener.onGameMenu(game);
                return true;
            };
            play.setOnKeyListener(more);
            cover.setOnKeyListener(more);
            favourite.setOnKeyListener(more);
            quit.setOnKeyListener(more);
            View.OnFocusChangeListener word = (v, focused) -> listener.onHeroFocus(focused ? ((TextView) v).getText() : null);
            favourite.setOnFocusChangeListener(word);
            quit.setOnFocusChangeListener(word);
            cover.setOnFocusChangeListener((v, focused) ->
                    listener.onHeroFocus(focused ? context.getString(R.string.console_hint_open) : null));
        }

        @Override
        void show(HomeHero hero, String key, boolean animate) {
            HomeModel.GameCard card = hero.games.get(hero.indexOf(key));
            boolean changed = shownKey != null && !shownKey.equals(card.key);
            game = card;
            shownKey = card.key;
            if (changed && !animate) listener.onHeroShown(card);
            ComputerDetails host = hosts.apply(card.hostUuid);
            CoverLoaders loaders = covers.get();
            if (loaders != null) {
                loaders.bind(CoverLoaders.coverHost(host, card.source), CoverLoaders.appOf(card.title, card.appId, card.source), image, imageText);
            }
            ResumeImageView wide = cover.findViewById(R.id.continue_wide_art);
            wide.bindWide(loaders, host, card, imageText, title);
            name(card, false);
            boolean away = OfflineLook.allAway(card.hostUuids, hosts);
            CharSequence state = away ? context.getString(R.string.console_host_offline) : ShelfAdapter.CardHolder.stateOf(context, card);
            cover.setContentDescription(ShelfAdapter.CardHolder.describe(context, card, ShelfAdapter.CardHolder.whereOf(context, card), state));
            if (state == null) state = ShelfAdapter.CardHolder.availabilityOf(context, card);
            stateChip.setText(state);
            stateChip.setVisibility(state == null ? View.GONE : View.VISIBLE);
            cover.findViewById(R.id.continue_bookmark).setVisibility(!away && card.badge == HomeModel.Badge.RUNNING
                    ? View.VISIBLE : View.GONE);
            // Store name lives cleanly inside hero_line ("Steam · Today") so no boxed pill floats above the title.
            storeChip.setVisibility(View.GONE);
            HomeHero.bindAction(play, listener, card, host, away);
            if (play.isFocused()) listener.onHeroFocus("");
            favourite.setVisibility(card.notAdded() ? View.GONE : View.VISIBLE);
            favourite.setIconResource(card.favourite ? R.drawable.ic_star_filled : R.drawable.ic_glass_star);
            favourite.setSelected(card.favourite);
            favourite.setContentDescription(context.getString(card.favourite ? R.string.console_favourite_remove : R.string.console_favourite_add));
            if (quit.isFocused()) play.requestFocus();
            quit.setVisibility(View.GONE);
            int lines = rows.getAdapter() == null ? 0 : rows.getAdapter().getItemCount();
            panel.setVisibility(lines > 0 ? View.VISIBLE : View.GONE);
            if (animate && changed) {
                if (rows.hasFocus()) play.requestFocus();
                enter();
            }
        }

        private void enter() {
            boolean animate = Motion.canAnimate(context);
            for (View part : new View[] {cover, title, stateChip}) {
                part.animate().cancel();
                part.setAlpha(animate ? 0.84f : 1f);
                if (!animate) continue;
                part.animate().alpha(1f).setDuration(180)
                        .setInterpolator(new android.view.animation.DecelerateInterpolator()).start();
            }
        }
    }
}
