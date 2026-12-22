package com.limelight.ui;

import com.limelight.nvstream.jni.NightjarJni;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;
import org.junit.Test;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;

import static org.junit.Assert.*;

/**
 * The wire contract with libnightjar_core: each request {@link StreamMenuModel} sends goes straight through
 * {@link NightjarJni#streamMenuCall} to the Rust library, and every response matches
 * protocol/android/src/stream_menu_contract.json.
 */
public class StreamMenuModelContractTest {
    private static JSONArray cases() throws Exception {
        for (String path : new String[] {"../protocol/android/src/stream_menu_contract.json", "protocol/android/src/stream_menu_contract.json"}) {
            File file = new File(path);
            if (file.isFile()) return new JSONArray(new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8));
        }
        throw new AssertionError("stream_menu_contract.json not found from " + new File(".").getAbsolutePath());
    }

    /**
     * A libnightjar_core from another build loads but lacks the call: the first menu opened crashed the stream on the UI
     * thread. Every failure of the call itself, and a null answer, is the model being unavailable.
     */
    @Test
    public void aCallThatFailsOrAnswersNothingIsRefusedAsUnavailable() {
        try {
            NightjarJni.forceUnavailableForTest(new UnsatisfiedLinkError("No implementation found for call"));
            StreamMenuModel.Refused e = refused(StreamMenuModel::picker);
            assertEquals("unavailable", e.code);
            assertTrue(e.detail.contains("No implementation found"));
            NightjarJni.forceUnavailableForTest(new IllegalStateException("broken"));
            assertEquals("unavailable", refused(() -> StreamMenuModel.chordLabel(new String[] {"A"})).code);
        } finally {
            NightjarJni.forceUnavailableForTest(null);
        }
        assertEquals("unavailable", refused(() -> StreamMenuModel.parseAnswer(null)).code);
        assertEquals("invalid", refused(() -> StreamMenuModel.parseAnswer("not json")).code);
        assertEquals("invalid", refused(() -> StreamMenuModel.parseAnswer(NightjarJni.streamMenuCall("not json"))).code);
    }

    private static StreamMenuModel.Refused refused(Call call) {
        try {
            call.run();
        } catch (StreamMenuModel.Refused e) {
            return e;
        } catch (JSONException e) {
            throw new AssertionError(e);
        }
        throw new AssertionError("not refused");
    }

    private interface Call {
        void run() throws StreamMenuModel.Refused, JSONException;
    }

    @Test
    public void everyRequestAndAnswerMatchesTheSharedContract() throws Exception {
        JSONArray cases = cases();
        Set<String> run = new HashSet<>();
        for (int i = 0; i < cases.length(); i++) {
            JSONObject fixture = cases.getJSONObject(i);
            String name = fixture.getString("name");
            JSONObject response = fixture.getJSONObject("response");
            switch (name) {
                case "built_ins": {
                    List<StreamMenuModel.BuiltIn> builtIns = StreamMenuModel.builtIns(Arrays.asList(new String[] {"ALT", "TAB"},
                            new String[] {"CTRL", "SHIFT", "ESC", "MEDIA_PLAY_PAUSE"}));
                    JSONArray expected = response.getJSONArray("ok");
                    assertEquals(expected.length(), builtIns.size());
                    assertEquals("task_manager", builtIns.get(0).id);
                    assertEquals("Ctrl + Shift + Esc", builtIns.get(0).label);
                    assertArrayEquals(new String[] {"CTRL", "SHIFT", "ESC"}, builtIns.get(0).keys);
                    for (StreamMenuModel.BuiltIn builtIn : builtIns) assertNotEquals("switch_window", builtIn.id);
                    break;
                }
                case "picker": {
                    List<StreamMenuModel.Key> keys = StreamMenuModel.picker();
                    JSONArray expected = response.getJSONArray("ok");
                    assertEquals(expected.length(), keys.size());
                    for (int k = 0; k < keys.size(); k++) {
                        assertEquals(expected.getJSONObject(k).getString("key"), keys.get(k).name);
                        assertEquals(expected.getJSONObject(k).getString("label"), keys.get(k).label);
                        assertEquals(expected.getJSONObject(k).getBoolean("modifier"), keys.get(k).modifier);
                    }
                    break;
                }
                case "validate":
                    assertArrayEquals(new String[] {"CTRL", "SHIFT", "ESC"},
                            StreamMenuModel.validate("Task Manager", new String[] {"ESC", "CTRL", "SHIFT"}));
                    break;
                case "validate_no_keys": {
                    StreamMenuModel.Refused e = refused(() -> StreamMenuModel.validate("x", new String[0]));
                    assertEquals("chord_length", e.code);
                    assertEquals("A null detail is no detail", "", e.detail);
                    assertEquals("chord_length", e.getMessage());
                    break;
                }
                case "validate_unknown_key": {
                    StreamMenuModel.Refused e = refused(() -> StreamMenuModel.validate("Old", new String[] {"CTRL", "ANDROID_KEYCODE_300"}));
                    assertEquals("unsupported_key", e.code);
                    assertEquals("ANDROID_KEYCODE_300", e.detail);
                    break;
                }
                case "chord_label":
                    assertEquals("Ctrl + Shift + Esc", StreamMenuModel.chordLabel(new String[] {"CTRL", "SHIFT", "ESC"}));
                    break;
                case "chord_label_picked_modifier_last":
                    assertEquals("Shift + Caps Lock", StreamMenuModel.chordLabel(new String[] {"CAPS_LOCK", "SHIFT"}));
                    break;
                case "mode_line":
                    assertEquals("1440p · 144 FPS · HEVC HDR", StreamMenuModel.modeLine(2560, 1440, 144, 0x0200, true));
                    break;
                case "mode_line_unknown":
                    assertNull(StreamMenuModel.modeLine(0, 0, 0, 0, false));
                    break;
                case "labels": {
                    Map<String, String> labels = StreamMenuModel.labels();
                    JSONObject expected = response.getJSONObject("ok");
                    assertEquals(expected.length(), labels.size());
                    assertEquals("return", labels.get(StreamMenuModel.CLOSE));
                    assertEquals("add_shortcut", labels.get(StreamMenuModel.ADD));
                    for (Iterator<String> ids = expected.keys(); ids.hasNext(); ) {
                        String id = ids.next();
                        assertEquals(id, expected.getString(id), labels.get(id));
                        if (!id.equals(StreamMenuModel.ADD)) assertNotEquals(id, 0, StreamMenu.tileLabel(labels.get(id)));
                    }
                    break;
                }
                case "hotkeys": {
                    List<StreamMenuModel.Hotkey> hotkeys = StreamMenuModel.hotkeys(new HashMap<>());
                    assertEquals(response.getJSONArray("ok").length(), hotkeys.size());
                    StreamMenuModel.Hotkey menu = hotkeys.get(0);
                    assertEquals("stream_menu", menu.id);
                    assertEquals("Ctrl + Alt + Shift + Tab", menu.chord.label);
                    assertEquals(7, menu.chord.modifiers);
                    assertEquals(9, menu.chord.vk);
                    assertFalse(menu.changed);
                    // Android's old Ctrl+Alt+Shift+M menu chord gave way to the mouse mode.
                    assertTrue(menu.old.isEmpty());
                    boolean mouseMode = false, mouseModeLock = false;
                    for (StreamMenuModel.Hotkey hotkey : hotkeys) {
                        if (hotkey.id.equals("mouse_mode")) {
                            mouseMode = true;
                            assertEquals("Ctrl + Alt + Shift + M", hotkey.chord.label);
                        } else if (hotkey.id.equals("mouse_mode_lock")) {
                            mouseModeLock = true;
                            assertEquals("Ctrl + Alt + Shift + A", hotkey.chord.label);
                        }
                    }
                    assertTrue(mouseMode && mouseModeLock);
                    assertArrayEquals(new String[] {"Ctrl", "Alt", "Shift", "Tab"}, menu.chord.caps);
                    assertNull(menu.taken);
                    break;
                }
                case "hotkeys_changed": {
                    Map<String, String> bindings = new HashMap<>();
                    bindings.put("cursor", "CTRL+F2");
                    bindings.put("overlay", "off");
                    for (StreamMenuModel.Hotkey hotkey : StreamMenuModel.hotkeys(bindings)) {
                        if (hotkey.id.equals("overlay")) {
                            assertNull(hotkey.chord);
                            assertTrue(hotkey.changed);
                        } else if (hotkey.id.equals("cursor")) {
                            assertArrayEquals(new String[] {"CTRL", "F2"}, hotkey.chord.keys);
                            assertEquals("Ctrl + Alt + Shift + P", hotkey.standard.label);
                            assertTrue(hotkey.old.isEmpty());
                        }
                    }
                    break;
                }
                case "check_hotkey":
                    assertArrayEquals(new String[] {"CTRL", "F2"}, StreamMenuModel.checkHotkey("cursor", new String[] {"F2", "CTRL"}, new HashMap<>()));
                    break;
                case "check_hotkey_taken": {
                    StreamMenuModel.Refused e = refused(() -> StreamMenuModel.checkHotkey("cursor",
                            new String[] {"CTRL", "ALT", "SHIFT", "Q"}, new HashMap<>()));
                    assertEquals("taken", e.code);
                    assertEquals("quit", e.detail);
                    break;
                }
                case "check_hotkey_length": {
                    StreamMenuModel.Refused e = refused(() -> StreamMenuModel.checkHotkey("quit",
                            new String[] {"CTRL", "ALT", "SHIFT", "Q", "W"}, new HashMap<>()));
                    assertEquals("hotkey_length", e.code);
                    break;
                }
                case "check_hotkey_lone_key":
                    assertArrayEquals(new String[] {"CTRL", "ALT", "SHIFT", "F2"},
                            StreamMenuModel.checkHotkey("cursor", new String[] {"F2"}, new HashMap<>()));
                    break;
                case "check_hotkey_typing":
                    assertEquals("hotkey_typing", refused(() -> StreamMenuModel.checkHotkey("cursor",
                            new String[] {"ALT", "Q"}, new HashMap<>())).code);
                    break;
                case "check_hotkey_shell":
                    assertEquals("reserved", refused(() -> StreamMenuModel.checkHotkey("cursor",
                            new String[] {"ALT", "TAB"}, new HashMap<>())).code);
                    break;
                case "check_reset": {
                    Map<String, String> bindings = new HashMap<>();
                    bindings.put("cursor", "CTRL+F2");
                    StreamMenuModel.checkReset("cursor", bindings);
                    break;
                }
                case "check_reset_taken": {
                    Map<String, String> bindings = new HashMap<>();
                    bindings.put("quit", "CTRL+ALT+SHIFT+TAB");
                    bindings.put("stream_menu", "off");
                    StreamMenuModel.Refused e = refused(() -> StreamMenuModel.checkReset("stream_menu", bindings));
                    assertEquals("taken", e.code);
                    assertEquals("quit", e.detail);
                    break;
                }
                default:
                    if (name.startsWith("check_hotkey_typing_")) {
                        // More typing chords, read from the case: AltGr+Shift, Shift with an arrow or punctuation, redo.
                        JSONObject request = fixture.getJSONObject("request");
                        assertEquals(name, "hotkey_typing", refused(() -> StreamMenuModel.checkHotkey(request.getString("id"),
                                strings(request.getJSONArray("keys")), new HashMap<>())).code);
                        break;
                    }
                    throw new AssertionError("a contract case this test does not send: " + name);
            }
            run.add(name);
        }
        assertEquals(cases.length(), run.size());
    }

    private static String[] strings(JSONArray array) throws JSONException {
        String[] out = new String[array.length()];
        for (int i = 0; i < out.length; i++) out[i] = array.getString(i);
        return out;
    }

    // JSON equality: the same keys and values, whatever the key order.
    private static boolean same(Object a, Object b) throws JSONException {
        if (a instanceof JSONObject && b instanceof JSONObject) {
            JSONObject x = (JSONObject) a, y = (JSONObject) b;
            if (x.length() != y.length()) return false;
            for (Iterator<String> keys = x.keys(); keys.hasNext(); ) {
                String key = keys.next();
                if (!y.has(key) || !same(x.get(key), y.get(key))) return false;
            }
            return true;
        }
        if (a instanceof JSONArray && b instanceof JSONArray) {
            JSONArray x = (JSONArray) a, y = (JSONArray) b;
            if (x.length() != y.length()) return false;
            for (int i = 0; i < x.length(); i++) if (!same(x.get(i), y.get(i))) return false;
            return true;
        }
        if (a instanceof Number && b instanceof Number) return ((Number) a).doubleValue() == ((Number) b).doubleValue();
        return a.equals(b);
    }
}
