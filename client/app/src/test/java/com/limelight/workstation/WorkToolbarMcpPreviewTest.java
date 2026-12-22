/** Renders Robolectric PNG previews of {@link WorkToolbar} in MCP active and paused states. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.os.Bundle;
import android.os.Looper;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;

import org.junit.Assume;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.Arrays;
import java.util.List;

/** Captures production {@link WorkToolbar} over a Redline/Games backdrop in dark and light themes. */
@RunWith(RobolectricTestRunner.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = 34, application = Application.class, qualifiers = "w851dp-h393dp-land-night-xhdpi")
public class WorkToolbarMcpPreviewTest {
    public static final class PreviewScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    private static final List<WorkHostState.AgentActionItem> SAMPLE_ACTIONS = Arrays.asList(
            new WorkHostState.AgentActionItem(1000L, "session_status", "1280x720 @ 1.0x spectator", "allowed"),
            new WorkHostState.AgentActionItem(1600L, "screen_capture", "1280x720 webp (diff 100%)", "allowed"),
            new WorkHostState.AgentActionItem(2200L, "mouse_action", "click search (842, 42)", "allowed"),
            new WorkHostState.AgentActionItem(2900L, "keyboard_type", "\"Redline\"", "allowed"),
            new WorkHostState.AgentActionItem(3600L, "wait_for_visual_change", "diff 34.2% in 180 ms", "allowed")
    );

    private static final List<WorkHostState.AgentActionItem> PAUSED_ACTIONS = Arrays.asList(
            new WorkHostState.AgentActionItem(1600L, "screen_capture", "1280x720 webp (diff 100%)", "allowed"),
            new WorkHostState.AgentActionItem(2200L, "mouse_action", "click search (842, 42)", "allowed"),
            new WorkHostState.AgentActionItem(2900L, "keyboard_type", "\"Redline\"", "allowed"),
            new WorkHostState.AgentActionItem(3600L, "wait_for_visual_change", "diff 34.2% in 180 ms", "allowed"),
            new WorkHostState.AgentActionItem(4200L, "human_override", "human input preempted agent", "preempted")
    );

    private static File outputDir() {
        String env = System.getenv("NIGHTJAR_PREVIEW_OUTPUT");
        Assume.assumeTrue("set NIGHTJAR_PREVIEW_OUTPUT to render WorkToolbar MCP previews",
                env != null && !env.isBlank());
        File dir = new File(env, "work");
        assertTrue(dir.isDirectory() || dir.mkdirs());
        return dir;
    }

    private static WorkHostState newState() {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "Studio PC", true);
        HostEndpoint endpoint = HostEndpoint.of(host, "unique", NativeApiFixtures.crypto());
        NativeApiClient client = new NativeApiClient(transport, endpoint);
        return new WorkHostState(client, Runnable::run, Runnable::run);
    }

    private static Bitmap loadFeatureArt() {
        String env = System.getenv("NIGHTJAR_PREVIEW_FEATURE_ART");
        if (env != null && !env.isBlank()) {
            File file = new File(env);
            if (file.isFile()) {
                Bitmap decoded = BitmapFactory.decodeFile(file.getAbsolutePath());
                if (decoded != null) {
                    return decoded;
                }
            }
        }
        String[] fallbacks = {
                "../site/assets/redline.webp",
                "client/site/assets/redline.webp",
                "../../client/site/assets/redline.webp"
        };
        for (String path : fallbacks) {
            File file = new File(path);
            if (file.isFile()) {
                Bitmap decoded = BitmapFactory.decodeFile(file.getAbsolutePath());
                if (decoded != null) {
                    return decoded;
                }
            }
        }
        return null;
    }

    private static Bitmap buildBackdrop(int width, int height, boolean dark, boolean paused) {
        Bitmap bmp = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bmp);
        Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        int topBg = dark ? 0xFF0E1117 : 0xFFF2F3F6;
        int bottomBg = dark ? 0xFF090B10 : 0xFFE6E8EE;
        paint.setShader(new LinearGradient(0, 0, 0, height, topBg, bottomBg, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, width, height, paint);
        paint.setShader(null);

        Bitmap art = loadFeatureArt();
        if (art != null) {
            // Subtle full-bleed cover wash underneath the remote desktop card.
            float scale = Math.max((float) width / art.getWidth(), (float) height / art.getHeight());
            int dw = Math.round(art.getWidth() * scale);
            int dh = Math.round(art.getHeight() * scale);
            Rect dst = new Rect((width - dw) / 2, (height - dh) / 2, (width + dw) / 2, (height + dh) / 2);
            paint.setAlpha(dark ? 88 : 54);
            canvas.drawBitmap(art, null, dst, paint);
            paint.setAlpha(255);
            paint.setColor(dark ? 0x99090B10 : 0xAAFFFFFF);
            canvas.drawRect(0, 0, width, height, paint);
        }

        // Framed Redline card in the lower viewport representing the streamed Games library.
        float cardW = width * 0.52f;
        float cardH = height * 0.34f;
        float left = (width - cardW) * 0.5f;
        float top = height - cardH - 36f;
        RectF card = new RectF(left, top, left + cardW, top + cardH);
        paint.setColor(dark ? 0xE6141821 : 0xF2FFFFFF);
        canvas.drawRoundRect(card, 24f, 24f, paint);
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(2f);
        paint.setColor(dark ? 0xFF2B3240 : 0xFFD0D5DE);
        canvas.drawRoundRect(card, 24f, 24f, paint);
        paint.setStyle(Paint.Style.FILL);

        if (art != null) {
            float artW = cardH * 1.48f;
            RectF artRect = new RectF(card.left + 16f, card.top + 16f, card.left + 16f + artW, card.bottom - 16f);
            canvas.save();
            android.graphics.Path clip = new android.graphics.Path();
            clip.addRoundRect(artRect, 14f, 14f, android.graphics.Path.Direction.CW);
            canvas.clipPath(clip);
            float scale = Math.max(artRect.width() / art.getWidth(), artRect.height() / art.getHeight());
            float dw = art.getWidth() * scale;
            float dh = art.getHeight() * scale;
            RectF dst = new RectF(
                    artRect.centerX() - dw * 0.5f,
                    artRect.centerY() - dh * 0.5f,
                    artRect.centerX() + dw * 0.5f,
                    artRect.centerY() + dh * 0.5f);
            canvas.drawBitmap(art, null, dst, paint);
            canvas.restore();
            art.recycle();

            float textX = artRect.right + 28f;
            paint.setColor(dark ? 0xFFF3F4F6 : 0xFF111827);
            paint.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.BOLD));
            paint.setTextSize(38f);
            canvas.drawText("Redline", textX, card.top + 68f, paint);

            paint.setColor(dark ? 0xFF9CA3AF : 0xFF4B5563);
            paint.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.NORMAL));
            paint.setTextSize(24f);
            canvas.drawText("Filtered · 1 of 14 games", textX, card.top + 108f, paint);

            int statusColor;
            if (dark) {
                statusColor = paused ? WorkStyle.AGENT_PAUSED_BORDER : WorkStyle.AGENT_ACTIVE_BORDER;
            } else {
                statusColor = paused ? 0xFFB45309 : 0xFF0F766E;
            }
            paint.setColor(statusColor);
            paint.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.BOLD));
            paint.setTextSize(22f);
            canvas.drawText(paused ? "Human pointer active" : "Agent matched query", textX, card.top + 150f, paint);
        }

        // Unmistakable zero-blur 2dp opaque perimeter border drawn by the Work viewport.
        int border = paused ? WorkStyle.AGENT_PAUSED_BORDER : WorkStyle.AGENT_ACTIVE_BORDER;
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(6f);
        paint.setColor(border);
        canvas.drawRect(3f, 3f, width - 3f, height - 3f, paint);
        return bmp;
    }

    private void renderPair(String themeName, boolean dark) throws IOException {
        File dir = outputDir();
        try (ActivityController<PreviewScreen> controller =
                     Robolectric.buildActivity(PreviewScreen.class).setup().visible()) {
            PreviewScreen activity = controller.get();
            int width = 1702;
            int height = 786;

            for (boolean paused : new boolean[]{false, true}) {
                WorkHostState state = newState();
                state.setAgentHud(new WorkHostState.AgentHudInfo(
                        !paused, paused, "Ctrl+Alt+Esc",
                        paused ? PAUSED_ACTIONS : SAMPLE_ACTIONS));

                WorkToolbar toolbar = new WorkToolbar(activity, state, () -> { });
                toolbar.hideControls();
                toolbar.setAgentFeedExpanded(true);
                toolbar.render();
                assertTrue(toolbar.isAgentBorderActive());
                assertEquals(View.VISIBLE, toolbar.agentBadge().getVisibility());
                assertEquals(paused ? View.GONE : View.VISIBLE, toolbar.agentTakeOverButton().getVisibility());
                assertEquals(View.VISIBLE, toolbar.agentFeedContainer().getVisibility());
                assertEquals(5, toolbar.agentFeedContainer().getChildCount());

                FrameLayout root = new FrameLayout(activity);
                ImageView bg = new ImageView(activity);
                Bitmap backdrop = buildBackdrop(width, height, dark, paused);
                bg.setImageBitmap(backdrop);
                bg.setScaleType(ImageView.ScaleType.FIT_XY);
                root.addView(bg, new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

                FrameLayout.LayoutParams barParams = new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP);
                int inset = WorkStyle.dp(activity, 12);
                barParams.setMargins(inset, inset, inset, inset);
                root.addView(toolbar, barParams);

                Shadows.shadowOf(Looper.getMainLooper()).idle();
                root.measure(
                        View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
                        View.MeasureSpec.makeMeasureSpec(height, View.MeasureSpec.EXACTLY));
                root.layout(0, 0, width, height);

                Bitmap out = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
                String name = String.format("android-mcp-%s-%s.png",
                        paused ? "paused" : "active", themeName);
                File destination = new File(dir, name);
                try (FileOutputStream fos = new FileOutputStream(destination)) {
                    root.draw(new Canvas(out));
                    assertTrue(out.compress(Bitmap.CompressFormat.PNG, 100, fos));
                } finally {
                    out.recycle();
                    backdrop.recycle();
                }
                assertTrue("Expected nonempty preview PNG: " + destination, destination.length() > 2000);
            }
        }
    }

    @Test
    @Config(qualifiers = "w851dp-h393dp-land-night-xhdpi")
    public void rendersDarkActiveAndPausedPreviews() throws IOException {
        renderPair("dark", true);
    }

    @Test
    @Config(qualifiers = "w851dp-h393dp-land-notnight-xhdpi")
    public void rendersLightActiveAndPausedPreviews() throws IOException {
        renderPair("light", false);
    }
}
