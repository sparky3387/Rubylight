package com.limelight.nativeapi;

import static com.limelight.nativeapi.NativeApiFixtures.classicHost;
import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static com.limelight.nativeapi.NativeApiFixtures.session;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.PairingManager;

import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

import java.io.File;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

public class ConsoleRepositoryTest {
    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    private final NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
    private final Map<String, List<NvApp>> classicApps = new HashMap<>();
    private long now = 5000;
    private File repoDir;
    private ConsoleRepository repository;

    @Before
    public void setUp() throws Exception {
        ConsoleRepository.resetForTests();
        repoDir = temporary.newFolder();
        repository = freshRepository();
    }

    @After
    public void tearDown() {
        ConsoleRepository.resetForTests();
    }

    private static NvApp app(int id, String name) {
        NvApp app = new NvApp(name, id, false);
        return app;
    }

    private void tower() {
        transport.reply("tower", "library", ok(library("t1",
                game("t-portal", 11, "Portal", "steam:400", false), game("t-zelda", 12, "Zelda", null, false))));
        transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
    }

    private void laptop() {
        transport.reply("laptop", "library", ok(library("l1",
                game("l-portal", 5, "portal", "steam:400", true), game("l-alan", 6, "Alan Wake", null, false))));
        transport.reply("laptop", "session", ok(NativeApiFixtures.IDLE));
    }

    @Test
    public void libraryGamesWithOneGameIdFromTwoHostsAreOneTitleAndOthersStayApart() throws Exception {
        tower();
        laptop();
        ConsoleSnapshot snapshot = repository.refresh(Arrays.asList(
                nativeHost("tower", "Tower", true), nativeHost("laptop", "Laptop", true)));
        List<String> titles = new ArrayList<>();
        for (ConsoleSnapshot.Title title : snapshot.titles) {
            titles.add(title.title);
        }
        // Sorted by name; the merged title is called by the copy that is running.
        assertEquals(Arrays.asList("Alan Wake", "portal", "Zelda"), titles);
        ConsoleSnapshot.Title portal = snapshot.titles.get(1);
        assertEquals(2, portal.sources.size());
        assertEquals("laptop", portal.sources.get(0).hostUuid);
        assertTrue(portal.sources.get(0).running);
        assertEquals("tower", portal.sources.get(1).hostUuid);
        assertEquals(ConsoleSnapshot.Status.LIVE, snapshot.host("tower").status);
        assertEquals(5000, snapshot.host("tower").fetchedAtMs);
        assertEquals("steam", portal.sources.get(1).installId == null ? null : "steam");
    }

    @Test
    public void aRenamedHostShowsItsAliasOnHomeLiveCachedAndClassic() throws Exception {
        tower();
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        tower.alias = "Living room";
        ConsoleSnapshot live = repository.refresh(Collections.singletonList(tower));
        assertEquals("Living room", live.host("tower").name);
        assertEquals("Living room", live.titles.get(0).sources.get(0).hostName);

        // Offline: the saved library is read, and the name still is the alias.
        ComputerDetails offline = nativeHost("tower", "Tower", false);
        offline.alias = "Living room";
        ConsoleSnapshot cached = repository.refresh(Collections.singletonList(offline));
        assertEquals(ConsoleSnapshot.Status.CACHED, cached.host("tower").status);
        assertEquals("Living room", cached.host("tower").name);

        ComputerDetails classic = classicHost("classic", "Sunshine");
        classic.alias = "Den";
        classicApps.put("classic", Collections.singletonList(app(1, "Desktop")));
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(classic));
        assertEquals("Den", snapshot.host("classic").name);
        assertEquals("Den", snapshot.titles.get(0).sources.get(0).hostName);
    }

    @Test
    public void aTitleWithoutAGameIdIsNeverMergedAcrossHostsEvenWithTheSameName() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-1", 1, "Notepad", null, false))));
        transport.reply("laptop", "library", ok(library("l", game("l-1", 1, "Notepad", null, false))));
        transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
        transport.reply("laptop", "session", ok(NativeApiFixtures.IDLE));
        ConsoleSnapshot snapshot = repository.refresh(Arrays.asList(
                nativeHost("tower", "Tower", true), nativeHost("laptop", "Laptop", true)));
        assertEquals(2, snapshot.titles.size());
    }

    @Test
    public void aHostThatCannotBeReachedKeepsShowingItsLastLibrary() throws Exception {
        tower();
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        repository.refresh(Collections.singletonList(tower));

        now = 9000;
        transport.replies.clear();
        transport.unreachable("tower");
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(tower));
        ConsoleSnapshot.Host host = snapshot.host("tower");
        assertEquals(ConsoleSnapshot.Status.CACHED, host.status);
        assertEquals(5000, host.fetchedAtMs);
        assertEquals(NativeApiException.Kind.NETWORK, host.error.getKind());
        assertEquals(2, snapshot.titles.size());
        assertEquals("t-zelda", snapshot.titles.get(1).sources.get(0).installId);
        assertEquals("/api/native/v1/cover/t-zelda", snapshot.titles.get(1).sources.get(0).coverPath);
    }

    @Test
    public void anOfflineHostIsReadFromTheCacheWithoutTouchingTheNetwork() throws Exception {
        tower();
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        transport.calls.clear();

        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", false)));
        assertTrue(transport.calls.isEmpty());
        assertEquals(ConsoleSnapshot.Status.CACHED, snapshot.host("tower").status);
        assertNull(snapshot.host("tower").error);
        assertEquals(2, snapshot.titles.size());
    }

    @Test
    public void cachedPaintsFromStorageOnlyAndAHostNeverReadIsUnavailable() throws Exception {
        tower();
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        transport.calls.clear();

        ConsoleSnapshot snapshot = repository.cached(Arrays.asList(
                nativeHost("tower", "Tower", true), nativeHost("fresh", "Fresh", true)));
        assertTrue(transport.calls.isEmpty());
        assertEquals(ConsoleSnapshot.Status.CACHED, snapshot.host("tower").status);
        assertEquals(ConsoleSnapshot.Status.UNAVAILABLE, snapshot.host("fresh").status);
        assertTrue(snapshot.host("fresh").sources.isEmpty());
    }

    @Test
    public void aFailedFirstReadIsUnavailableWithTheReason() throws Exception {
        transport.unreachable("tower");
        ConsoleSnapshot.Host host = repository.refresh(
                Collections.singletonList(nativeHost("tower", "Tower", true))).host("tower");
        assertEquals(ConsoleSnapshot.Status.UNAVAILABLE, host.status);
        assertEquals(NativeApiException.Kind.NETWORK, host.error.getKind());
    }

    @Test
    public void aHostWithoutTheNativeApiListsItsClassicApps() throws Exception {
        classicApps.put("sun", Arrays.asList(app(1, "Desktop"), app(2, "Steam Big Picture")));
        ComputerDetails sunshine = classicHost("sun", "Sunshine PC");
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(sunshine));
        assertTrue(transport.calls.isEmpty());
        ConsoleSnapshot.Host host = snapshot.host("sun");
        assertEquals(ConsoleSnapshot.Status.CLASSIC, host.status);
        assertEquals(2, snapshot.titles.size());
        ConsoleSnapshot.Source desktop = snapshot.titles.get(0).sources.get(0);
        assertEquals("Desktop", desktop.title);
        assertEquals(1, desktop.appId);
        assertNull(desktop.installId);
        assertNull(desktop.coverPath);
        assertEquals("host:sun:1", snapshot.titles.get(0).key);
    }

    @Test
    public void aClassicHostWithoutAKnownAppListIsUnavailableAndAnUnpairedOneIsLeftOut() throws Exception {
        ComputerDetails sunshine = classicHost("sun", "Sunshine PC");
        ComputerDetails stranger = classicHost("stranger", "Stranger");
        stranger.pairState = PairingManager.PairState.NOT_PAIRED;
        classicApps.put("stranger", Collections.singletonList(app(1, "Desktop")));
        ConsoleSnapshot snapshot = repository.refresh(Arrays.asList(sunshine, stranger));
        assertEquals(ConsoleSnapshot.Status.UNAVAILABLE, snapshot.host("sun").status);
        assertNull(snapshot.host("stranger"));
        assertTrue(snapshot.titles.isEmpty());
    }

    @Test
    public void aRunningOrSuspendedSessionOnAnyHostIsContinuePlayingRunningFirst() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-portal", 11, "Portal", "steam:400", false))));
        transport.reply("tower", "session", ok(session("suspended", "you",
                "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[{\"id\":\"resume\",\"allowed\":true}]")));
        transport.reply("laptop", "library", ok(library("l", game("l-alan", 6, "Alan Wake", null, true))));
        transport.reply("laptop", "session", ok(session("streaming", "other_device",
                "{\"install_id\":\"l-alan\",\"app_id\":6,\"title\":\"Alan Wake\"}", "[]")));
        ConsoleSnapshot snapshot = repository.refresh(Arrays.asList(
                nativeHost("tower", "Tower", true), nativeHost("laptop", "Laptop", true)));
        assertEquals(2, snapshot.continuePlaying.size());
        ConsoleSnapshot.Continue first = snapshot.continuePlaying.get(0);
        assertEquals(ConsoleSnapshot.ContinueKind.RUNNING, first.kind);
        assertEquals("Laptop", first.hostName);
        assertEquals(NativeSession.Owner.OTHER_DEVICE, first.session.owner);
        assertEquals("l-alan", first.source.installId);
        ConsoleSnapshot.Continue second = snapshot.continuePlaying.get(1);
        assertEquals(ConsoleSnapshot.ContinueKind.SUSPENDED, second.kind);
        assertTrue(second.session.allows(NativeSession.ActionId.RESUME));
    }

    @Test
    public void theRepaintFromStorageBetweenTwoReadsKeepsTheRunningGame() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-portal", 11, "Portal", "steam:400", false))));
        transport.reply("tower", "session", ok(session("streaming", "you",
                "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[]")));
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));

        ConsoleSnapshot repaint = repository.cached(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals(ConsoleSnapshot.Status.CACHED, repaint.host("tower").status);
        assertEquals(1, repaint.continuePlaying.size());
        assertEquals(ConsoleSnapshot.ContinueKind.RUNNING, repaint.continuePlaying.get(0).kind);

        // Gone offline, nothing is known to run there any more.
        ConsoleSnapshot offline = repository.cached(Collections.singletonList(nativeHost("tower", "Tower", false)));
        assertNull(offline.host("tower").session);
        assertTrue(offline.continuePlaying.isEmpty());
    }

    @Test
    public void aReadThatFindsNoSessionForgetsTheRunningGame() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-portal", 11, "Portal", "steam:400", false))));
        transport.reply("tower", "session", ok(session("streaming", "you",
                "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[]")));
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));

        transport.reply("tower", "session", "{\"error\":{\"kind\":\"status\",\"message\":\"boom\",\"http_status\":500}}");
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));

        assertNull(repository.cached(Collections.singletonList(nativeHost("tower", "Tower", true))).host("tower").session);
    }

    @Test
    public void aSessionThatFailsToLoadDoesNotCostTheLibrary() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-portal", 11, "Portal", null, false))));
        transport.reply("tower", "session", "{\"error\":{\"kind\":\"status\",\"message\":\"boom\",\"http_status\":500}}");
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals(ConsoleSnapshot.Status.LIVE, snapshot.host("tower").status);
        assertNull(snapshot.host("tower").session);
        assertEquals(1, snapshot.titles.size());
        assertTrue(snapshot.continuePlaying.isEmpty());
    }

    @Test
    public void aRunningGameOnAClassicHostIsContinuePlayingToo() throws Exception {
        classicApps.put("sun", Arrays.asList(app(1, "Desktop"), app(2, "Steam Big Picture")));
        ComputerDetails sunshine = classicHost("sun", "Sunshine PC");
        sunshine.runningGameId = 2;
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(sunshine));
        assertEquals(1, snapshot.continuePlaying.size());
        assertEquals("Steam Big Picture", snapshot.continuePlaying.get(0).title);
        assertEquals(ConsoleSnapshot.ContinueKind.RUNNING, snapshot.continuePlaying.get(0).kind);
        assertNull(snapshot.continuePlaying.get(0).session);
    }

    @Test
    public void recentsFollowTheSessionsNewestFirstWithoutRepeatingARunningGame() throws Exception {
        transport.reply("tower", "library", ok(library("t",
                game("t-portal", 11, "Portal", null, false), game("t-zelda", 12, "Zelda", null, false),
                game("t-doom", 13, "Doom", null, false))));
        transport.reply("tower", "session", ok(session("streaming", "you",
                "{\"install_id\":\"t-doom\",\"app_id\":13,\"title\":\"Doom\"}", "[]")));
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        now = 100;
        repository.recordLaunch(tower, app(11, "Portal"));
        now = 200;
        repository.recordLaunch(tower, app(13, "Doom"));
        now = 300;
        repository.recordLaunch(tower, app(12, "Zelda"));
        now = 400;
        repository.recordLaunch(tower, app(11, "Portal"));

        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(tower));
        List<String> order = new ArrayList<>();
        for (ConsoleSnapshot.Continue entry : snapshot.continuePlaying) {
            order.add(entry.kind + ":" + entry.title);
        }
        assertEquals(Arrays.asList("RUNNING:Doom", "RECENT:Portal", "RECENT:Zelda"), order);
        assertEquals(400, snapshot.continuePlaying.get(1).playedAtMs);
        assertEquals("t-portal", snapshot.continuePlaying.get(1).source.installId);
    }

    @Test
    public void onlyStreamLaunchesAreRecentAndAGameTheHostNoLongerHasIsDropped() throws Exception {
        transport.reply("tower", "library", ok(library("t", game("t-portal", 11, "Portal", null, false))));
        transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        NvApp inputOnly = app(11, "Portal");
        inputOnly.setSmallStreamInputOnly(true);
        repository.recordLaunch(tower, inputOnly);
        assertTrue(repository.cached(Collections.singletonList(tower)).continuePlaying.isEmpty());

        repository.recordLaunch(tower, app(99, "Uninstalled"));
        repository.recordLaunch(tower, app(11, "Portal"));
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(tower));
        assertEquals(1, snapshot.continuePlaying.size());
        assertEquals("Portal", snapshot.continuePlaying.get(0).title);
    }

    @Test
    public void recentsOfAHostWithNoLibraryYetAreKeptAndOfAnUnknownHostLeftOut() throws Exception {
        transport.unreachable("tower");
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        repository.recordLaunch(tower, app(11, "Portal"));
        repository.recordLaunch(nativeHost("gone", "Gone", true), app(1, "Elsewhere"));
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(tower));
        assertEquals(1, snapshot.continuePlaying.size());
        assertEquals("Portal", snapshot.continuePlaying.get(0).title);
        assertNull(snapshot.continuePlaying.get(0).source);
    }

    @Test
    public void forgettingAHostDropsItsCacheAndRecents() throws Exception {
        tower();
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        repository.refresh(Collections.singletonList(tower));
        repository.recordLaunch(tower, app(11, "Portal"));
        assertTrue(new File(new File(repoDir, "console-library"), "tower.json").isFile());

        repository.forgetHost("tower");
        assertFalse(new File(new File(repoDir, "console-library"), "tower.json").isFile());
        assertTrue(repository.cached(Collections.singletonList(tower)).continuePlaying.isEmpty());
    }

    @Test
    public void aHostWhoseEndpointIsMissingFallsBackToTheCache() throws Exception {
        tower();
        ComputerDetails tower = nativeHost("tower", "Tower", true);
        repository.refresh(Collections.singletonList(tower));
        tower.serverCert = null;
        transport.calls.clear();
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(tower));
        assertTrue(transport.calls.isEmpty());
        assertEquals(ConsoleSnapshot.Status.CACHED, snapshot.host("tower").status);
        assertFalse(snapshot.titles.isEmpty());
        assertSame(snapshot.hosts.get(0), snapshot.host("tower"));
    }

    private static String capabilitiesReply(boolean hostControl) {
        return ok("{\"api_version\":1,\"host\":{\"name\":\"Tower\",\"version\":\"3.0.0\",\"unique_id\":\"U\"},"
                + "\"features\":[\"library\"],\"permissions\":{\"list\":true,\"view\":true,"
                + "\"launch\":true,\"host_control\":" + hostControl + "}}");
    }

    @Test
    public void capabilitiesCarryHostControlOfThisDeviceAndAreNullWhereTheyCannotBeRead() {
        transport.reply("tower", "capabilities", capabilitiesReply(true));
        transport.reply("laptop", "capabilities", capabilitiesReply(false));
        assertTrue(repository.capabilities(nativeHost("tower", "Tower", true)).hostControl);
        assertFalse(repository.capabilities(nativeHost("laptop", "Laptop", true)).hostControl);
        // A classic host has no native API to ask, and one that does not answer has no permissions to show.
        assertNull(repository.capabilities(classicHost("old", "Old PC")));
        assertNull(repository.capabilities(nativeHost("gone", "Gone", true)));
        assertFalse(transport.calls.contains("old|capabilities"));
    }

    private static final String FOUND = "{\"install_id\":null,\"title\":\"Celeste\",\"game_id\":null,"
            + "\"store\":{\"source\":\"gog\",\"name\":\"GOG\"},\"installed\":true,\"added\":false}";
    private static final String FOUND_TOO = "{\"title\":\"Hades\",\"store\":{\"source\":\"epic\"},\"added\":false}";
    private static final String PLAYED = "{\"install_id\":\"t-hades\",\"app_id\":13,\"title\":\"Hades II\","
            + "\"store\":{\"source\":\"epic\",\"id\":\"h2\",\"name\":\"Epic Games\"},\"installed\":false,"
            + "\"last_played\":1761300000}";

    private void unaddedTower(boolean advertised) {
        transport.reply("tower", "capabilities", ok("{\"api_version\":1,\"features\":[\"library\""
                + (advertised ? ",\"library.unadded\"" : "") + "],\"permissions\":{\"list\":true}}"));
        transport.reply("tower", "library", ok(library("t1", game("t-portal", 11, "Portal", "steam:400", false),
                PLAYED, FOUND, FOUND_TOO)));
        transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
    }

    @Test
    public void aHostWithTheUnaddedFeatureIsAskedForThemAndKeepsTheFeatureOffline() throws Exception {
        unaddedTower(true);
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals("include=unadded", transport.arguments.get(transport.calls.indexOf("tower|library")));
        assertTrue(snapshot.host("tower").has(NativeCapabilities.LIBRARY_UNADDED));

        // Read once while the repository lives.
        repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals(1, Collections.frequency(transport.calls, "tower|capabilities"));

        transport.calls.clear();
        ConsoleSnapshot offline = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", false)));
        assertTrue(transport.calls.isEmpty());
        assertEquals(ConsoleSnapshot.Status.CACHED, offline.host("tower").status);
        assertTrue(offline.host("tower").has(NativeCapabilities.LIBRARY_UNADDED));
    }

    @Test
    public void aHostWithoutTheFeatureOrWithoutCapabilitiesIsAskedForItsLibraryOnly() throws Exception {
        unaddedTower(false);
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals("", transport.arguments.get(transport.calls.indexOf("tower|library")));
        assertFalse(snapshot.host("tower").has(NativeCapabilities.LIBRARY_UNADDED));

        transport.replies.remove("tower|capabilities");
        ConsoleRepository fresh = freshRepository();
        transport.calls.clear();
        transport.arguments.clear();
        ConsoleSnapshot unanswered = fresh.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals(ConsoleSnapshot.Status.LIVE, unanswered.host("tower").status);
        assertEquals("", transport.arguments.get(transport.calls.indexOf("tower|library")));
        // The features stored with the last library stand in for the ones the host did not say.
        assertEquals(Collections.singleton("library"), unanswered.host("tower").features);
    }

    private ConsoleRepository freshRepository() {
        ConsoleRepository.resetForTests();
        return new ConsoleRepository(repoDir, transport,
                computer -> NativeApiFixtures.endpoint(computer, "unique", NativeApiFixtures.crypto()),
                computer -> classicApps.get(computer.uuid), () -> now, null);
    }

    @Test
    public void aFailedCapabilitiesCallKeepsTheStoredFeaturesIsNotRepeatedEachRefresh()
            throws Exception {
        unaddedTower(true);
        List<ComputerDetails> hosts = Collections.singletonList(nativeHost("tower", "Tower", true));
        repository.refresh(hosts);

        transport.replies.remove("tower|capabilities");
        ConsoleRepository fresh = freshRepository();
        transport.calls.clear();
        transport.arguments.clear();
        ConsoleSnapshot unanswered = fresh.refresh(hosts);
        assertEquals(1, Collections.frequency(transport.calls, "tower|capabilities"));
        // The library is still asked for the games not added, and saving it does not drop the feature.
        assertEquals("include=unadded", transport.arguments.get(transport.calls.indexOf("tower|library")));
        assertTrue(unanswered.host("tower").has(NativeCapabilities.LIBRARY_UNADDED));

        // Within the 5-minute cooldown, capabilities are not re-asked and cached features remain active.
        assertTrue(fresh.refresh(hosts).host("tower").has(NativeCapabilities.LIBRARY_UNADDED));
        assertEquals(1, Collections.frequency(transport.calls, "tower|capabilities"));
    }

    @Test
    public void aStarWithNoIdIsNotTakenByAGameTheHostHasNotAdded() throws Exception {
        unaddedTower(true);
        // A star from before ids, on app id 0; the found games have neither an id nor an app id.
        repository.setFavourite("tower", "Tower", "", 0, "Celeste", true);
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertTrue(snapshot.favourites.isEmpty());
    }

    @Test
    public void whetherTheHostCanStartAGameReachesItsSource() throws Exception {
        transport.reply("tower", "library", ok(library("t1",
                "{\"install_id\":\"t-a\",\"app_id\":1,\"title\":\"Alan Wake\",\"launchable\":false}",
                game("t-portal", 11, "Portal", null, false))));
        transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        assertEquals(Boolean.FALSE, snapshot.titles.get(0).sources.get(0).launchable);
        assertNull(snapshot.titles.get(1).sources.get(0).launchable);
    }

    @Test
    public void theStoreAndThePlayedAndAddedStateReachTheTitles() throws Exception {
        unaddedTower(true);
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        Map<String, ConsoleSnapshot.Source> byTitle = new HashMap<>();
        for (ConsoleSnapshot.Title title : snapshot.titles) {
            byTitle.put(title.title, title.sources.get(0));
        }
        assertEquals(4, snapshot.titles.size());
        ConsoleSnapshot.Source hades = byTitle.get("Hades II");
        assertEquals("epic", hades.storeSource);
        assertEquals("Epic Games", hades.storeName);
        assertEquals(Long.valueOf(1761300000L), hades.lastPlayed);
        assertEquals(Boolean.FALSE, hades.installed);
        assertTrue(hades.added);
        assertEquals("steam", byTitle.get("Portal").storeSource);
        assertNull(byTitle.get("Portal").lastPlayed);
        // Two found games with no ids at all are two titles, not one under app id 0.
        assertFalse(byTitle.get("Celeste").added);
        assertFalse(byTitle.get("Hades").added);
        assertEquals("", byTitle.get("Celeste").installId);
    }

    @Test
    public void snapshotParsesCapabilitiesFetchedDistinctZeroAppIdsMixedCaseGameIdAndRenumberedContinue()
            throws Exception {
        // 1. capabilitiesFetched flag parses from Rust JSON (defaulting false when omitted).
        ConsoleSnapshot withFlag = ConsoleSnapshot.fromRustJson(
                "{\"titles\":[],\"hidden_titles\":[],\"continue_playing\":[],\"recents\":[],\"starred\":[],"
                        + "\"sessions\":{},\"host_states\":["
                        + "{\"uuid\":\"h1\",\"name\":\"One\",\"status\":\"LIVE\",\"fetched_at_ms\":1,\"features\":[\"wake\"],\"capabilities_fetched\":true},"
                        + "{\"uuid\":\"h2\",\"name\":\"Two\",\"status\":\"LIVE\",\"fetched_at_ms\":1,\"features\":[\"wake\"]}"
                        + "]}",
                Collections.emptyList(), Collections.emptyMap());
        assertTrue(withFlag.host("h1").capabilitiesFetched);
        assertFalse(withFlag.host("h2").capabilitiesFetched);

        // 2. Two app_id=0 entries with distinct install_ids stay two distinct Titles.
        transport.reply("pc1", "library", ok(library("r1",
                game("u1", 0, "One", null, false),
                game("u2", 0, "Two", null, false))));
        transport.reply("pc1", "session", ok(NativeApiFixtures.IDLE));
        ConsoleSnapshot zeroIds = repository.refresh(Collections.singletonList(nativeHost("pc1", "PC1", true)));
        assertEquals(2, zeroIds.titles.size());

        // 3. Mixed-case game_id merges shown and hidden copies into 1 Title.
        transport.reply("h1", "library", ok(library("r1", game("i1", 1, "Portal", "Steam:400", false))));
        transport.reply("h1", "session", ok(NativeApiFixtures.IDLE));
        transport.reply("h2", "library", ok(library("r2", game("i2", 2, "Portal", "steam:400", false))));
        transport.reply("h2", "session", ok(NativeApiFixtures.IDLE));
        ConsoleSnapshot initial = repository.refresh(Arrays.asList(
                nativeHost("h1", "H1", true), nativeHost("h2", "H2", true)));
        repository.setHidden(Collections.singletonList(initial.host("h2").sources.get(0)), true);
        ConsoleSnapshot mergedCase = repository.cached(Arrays.asList(
                nativeHost("h1", "H1", true), nativeHost("h2", "H2", true)));
        assertEquals(1, mergedCase.titles.size());
        assertEquals(2, mergedCase.titles.get(0).sources.size());

        // 4. Renumbered running game deduplicates continuePlaying and findSource picks matching install_id over reused app_id.
        ComputerDetails pc1 = nativeHost("pc1", "PC1", true);
        ConsoleSnapshot renum = ConsoleSnapshot.fromRustJson(
                "{\"titles\":["
                        + "{\"key\":\"app:pc1:beta\",\"title\":\"Beta\",\"copies\":[{\"host\":1,\"host_uid\":\"pc1\",\"host_name\":\"PC1\",\"title\":\"Beta\",\"index\":0,\"online\":true,\"app_id\":10,\"install_id\":\"beta\",\"running\":false,\"installed\":true,\"added\":true,\"is_native\":true,\"has_cover\":false,\"cover_version\":\"\",\"collections\":[]}]},"
                        + "{\"key\":\"app:pc1:alpha\",\"title\":\"Alpha\",\"copies\":[{\"host\":1,\"host_uid\":\"pc1\",\"host_name\":\"PC1\",\"title\":\"Alpha\",\"index\":1,\"online\":true,\"app_id\":20,\"install_id\":\"alpha\",\"running\":true,\"installed\":true,\"added\":true,\"is_native\":true,\"has_cover\":false,\"cover_version\":\"\",\"collections\":[]}]},"
                        + "{\"key\":\"app:pc1:gamma\",\"title\":\"Gamma\",\"copies\":[{\"host\":1,\"host_uid\":\"pc1\",\"host_name\":\"PC1\",\"title\":\"Gamma\",\"index\":2,\"online\":true,\"app_id\":30,\"install_id\":\"gamma\",\"running\":false,\"installed\":true,\"added\":true,\"is_native\":true,\"has_cover\":false,\"cover_version\":\"\",\"collections\":[]}]}"
                        + "],"
                        + "\"hidden_titles\":[],"
                        + "\"continue_playing\":[{\"host\":1,\"host_uid\":\"pc1\",\"host_name\":\"PC1\",\"app_id\":20,\"install_id\":\"alpha\",\"title\":\"Alpha\",\"playing\":\"Streaming\"}],"
                        + "\"recents\":["
                        + "{\"host\":\"pc1\",\"install_id\":\"alpha\",\"app_id\":10,\"title\":\"Alpha\",\"at\":9999},"
                        + "{\"host\":\"pc1\",\"install_id\":\"gamma\",\"app_id\":10,\"title\":\"Gamma\",\"at\":8888}"
                        + "],"
                        + "\"starred\":[],\"sessions\":{},\"host_states\":[{\"uuid\":\"pc1\",\"name\":\"PC1\",\"status\":\"LIVE\",\"fetched_at_ms\":1,\"features\":[]}]}",
                Collections.singletonList(pc1), Collections.emptyMap());
        assertEquals(2, renum.continuePlaying.size());
        assertEquals(ConsoleSnapshot.ContinueKind.RUNNING, renum.continuePlaying.get(0).kind);
        assertEquals("alpha", renum.continuePlaying.get(0).source.installId);
        assertEquals(ConsoleSnapshot.ContinueKind.RECENT, renum.continuePlaying.get(1).kind);
        assertEquals("gamma", renum.continuePlaying.get(1).source.installId);
        assertEquals(30, renum.continuePlaying.get(1).appId);
    }

    @Test
    public void classicHostPreservesPerAppHdrSupported() throws Exception {
        NvApp hdrApp = new NvApp("HDR Game", 1, true);
        NvApp sdrApp = new NvApp("SDR Game", 2, false);
        classicApps.put("sun", Arrays.asList(hdrApp, sdrApp));
        ConsoleSnapshot snapshot = repository.refresh(Collections.singletonList(classicHost("sun", "Sunshine PC")));
        assertEquals(2, snapshot.titles.size());
        assertTrue(snapshot.host("sun").sources.get(0).hdrSupported);
        assertFalse(snapshot.host("sun").sources.get(1).hdrSupported);
    }
}
