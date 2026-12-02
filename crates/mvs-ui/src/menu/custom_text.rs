//! The words of the port's own menu features, the ones the beta has no line for (web/src/custom/text.ts): the custom
//! lobby's experimental settings and the rules they turn on. English only; the beta's own text comes from the
//! player's Game.locres. The HUD's lines are `hud::custom_text`.

/// The custom lobby's start blocker of a big match (more than four players) whose enabled maps hold none of it, in
/// the words of the build's "Too many players for selected game mode".
pub const BLOCKER_NO_BIG_MAP: &str = "Too many players for selected maps";
/// The custom lobby's start blocker while every human is a spectator: a match of bots alone has nobody to play it.
pub const BLOCKER_NO_PLAYER: &str = "At least one player must be in the match";

/// The tag on a custom map's tile, in the place of the build's Experimental tag.
pub const CUSTOM_TAG: &str = "CUSTOM";

/// A shipped layout's map name by its key; the key itself for one with no name here.
pub fn custom_map_name(key: &str) -> &str {
    match key {
        "rising" => "Rising Arena",
        _ => key,
    }
}

pub const EXPERIMENTAL_BUTTON: &str = "EXPERIMENTAL";
pub const EXPERIMENTAL_TITLE: &str = "Experimental";
pub const STOCK_MODE: &str = "Stock Mode";
pub const KO_CAM: &str = "KO Cam";
pub const PLAY_OF_THE_MATCH: &str = "Play of the Match";
pub const CHAOS_WHEEL: &str = "Chaos Wheel";
/// The custom lobby's button of the Chaos Wheel's page, and the page's rows.
pub const WHEEL_BUTTON: &str = "CHAOS WHEEL";
pub const WHEEL_TIME: &str = "Time per Change";
pub const WHEEL_WARNING: &str = "Warning";
pub const WHEEL_EVENTS: &str = "Chaos Events";
pub const WHEEL_TWO: &str = "Two at Once";
pub const WHEEL_POOL: &str = "Mutators";
/// The pool's quick picks.
pub const POOL_ALL: &str = "All";
pub const POOL_MILD: &str = "Mild Only";
pub const POOL_NO_CHAOS: &str = "No Chaos";
/// The Chaos events' rates, in `mvs_mutators::ChaosRate::ALL`'s order.
pub const WHEEL_RATES: [&str; 4] = ["Off", "Rare", "Normal", "Often"];
/// A time of the wheel's rows.
pub fn seconds(n: u32) -> String {
    format!("{n} Seconds")
}
/// A tier's name (`mvs_mutators::Tier`).
pub fn tier_name(t: mvs_mutators::Tier) -> &'static str {
    match t {
        mvs_mutators::Tier::Mild => "Mild",
        mvs_mutators::Tier::Wild => "Wild",
        mvs_mutators::Tier::Chaos => "Chaos",
    }
}
pub const OFF: &str = "Off";
pub const ON: &str = "On";
pub const MUTATOR: &str = "Mutators";
/// The mutators row's label with more than one ticked.
pub fn mutator_count(n: usize) -> String {
    format!("{n} Mutators")
}
/// The Chaos queue, in the build's Casual (Silly) card's place: the card's title and subtitle, and the queue's name
/// in the lists of queues (the searching and pre-match labels).
pub const CHAOS_QUEUE_TITLE: &str = "Chaos Queue";
pub const CHAOS_QUEUE_SUB: &str = "A new mutator every 20 seconds";
pub const CHAOS_QUEUE: &str = "CHAOS";
/// The mutators row's values, in the order of mvs_protocol::lobby_rules::LOBBY_MUTATORS: Off clears the list.
pub const MUTATORS: [&str; 30] = [
    "Off",
    "Silly (Random)",
    "Big Head",
    "Grow",
    "Giant",
    "Miniature",
    "Low Gravity",
    "Instant Kill",
    "Shields Up",
    "Unlimited Jumps",
    "Ability Frenzy",
    "Heavy Hitters",
    "Air Show",
    "Double Damage",
    "Ice Charge",
    "Freeze Touch",
    "Random Items",
    "Final Point Shrink",
    "Moon Jump",
    "Featherweight",
    "Heavyweight",
    "Vampire",
    "Dodge Frenzy",
    "Rising Lava",
    "Ghosts",
    "Ice Rink",
    "Wind",
    "Black Hole",
    "Flood",
    "Storm Flood",
];
/// The name of a Chaos Wheel mutator (`mvs_mutators::ALL`'s keys); "" for a key not on the list.
pub fn wheel_name(key: &str) -> &'static str {
    match key {
        "Mutator_Giant" => "Giant",
        "Mutator_Miniature" => "Miniature",
        "Mutator_BigHeadAbilityBoost" => "Big Head",
        "Mutator_LowGravity" => "Low Gravity",
        "Mutator_Boost_UnlimitedJumps" => "Unlimited Jumps",
        "Mutator_Boost_CooldownReductionLarge" => "Ability Frenzy",
        "Mutator_Boost_AttacksBreakArmor" => "Heavy Hitters",
        "Mutator_Boost_WeakenOnHit" => "Double Damage",
        "Mutator_Boost_ChargeFreeze" => "Ice Charge",
        "Mutator_Boost_IceGauntlets" => "Freeze Touch",
        "Mutator_Boost_AdditionalAirSpecial" => "Air Show",
        "Mutator_GreyHealth" => "Shields Up",
        "Mutator_RandomItemSpawns" => "Random Items",
        "Mutator_GrowWithDamage" => "Grow",
        "Mutator_InstantKill" => "Sudden Death",
        "Mutator_ShrinkBlastBoxLastPoint" => "Shrinking Arena",
        "Chaos_MoonJump" => "Moon Jump",
        "Chaos_Featherweight" => "Featherweight",
        "Chaos_Heavyweight" => "Heavyweight",
        "Chaos_Vampire" => "Vampire",
        "Chaos_DodgeFrenzy" => "Dodge Frenzy",
        "Chaos_BombRain" => "Bomb Rain",
        "Chaos_ProjectileParty" => "Projectile Party",
        "Chaos_LavaFloor" => "Rising Lava",
        "Chaos_Ghosts" => "Ghosts",
        "Chaos_IceRink" => "Ice Rink",
        "Chaos_Wind" => "Wind",
        "Chaos_Magnet" => "Black Hole",
        "Chaos_Flood" => "Flood",
        "Chaos_StormFlood" => "Storm Flood",
        "Chaos_DamageSwap" => "Damage Swap",
        "Chaos_Shuffle" => "Shuffle",
        "Chaos_FreshStart" => "Fresh Start",
        "Chaos_Underdog" => "Underdog",
        "Chaos_HotPotato" => "Hot Potato",
        "Chaos_BodySwap" => "Body Swap",
        _ => "",
    }
}
/// The wheel's names by `mvs_mutators::ALL` index.
pub fn wheel_names() -> Vec<&'static str> {
    mvs_mutators::keys().map(wheel_name).collect()
}
/// The lobby's ring-out drop under the stock rule.
pub const STOCKS: &str = "Stocks";
/// The custom game browser's tag on a row: the backend the lobby was found on.
pub const BACKEND_RELAY: &str = "Relay";
pub const BACKEND_EPIC: &str = "Epic";
pub const BACKEND_LAN: &str = "LAN";
pub const INVITED_ONLY: &str = "Invited Players Only";
pub const INVITED_ONLY_REFUSED: &str = "This lobby lets in invited players only. Ask a player in it to invite you.";
pub const INVITE_REFUSED: &str = "The invite was not sent: too many invites at once. Wait a moment and invite again.";
pub const LIMITED: &str = "Too many requests to the server. Wait a minute and try again.";
/// The Graphics page's Max Framerate row (the build has no frame rate limit row): its label, the item of no limit
/// (after the display's rate when it is known) and its tooltip.
pub const FRAME_RATE_LABEL: &str = "Max Framerate";
pub const FRAME_RATE_NONE: &str = "Display Rate";
pub const FRAME_RATE_UNLIMITED: &str = "Unlimited";
pub const FRAME_RATE_TOOLTIP: &str = "Set the most frames drawn per second. Display Rate draws one for every refresh \
     of your display. A limit above your display's refresh, or Unlimited, does not wait for the display and may tear.";
/// The Graphics page's Weather Effects row (the port's own weather over a match): its label and tooltip.
pub const WEATHER_EFFECTS_LABEL: &str = "Weather Effects";
pub const WEATHER_EFFECTS_TOOLTIP: &str = "Draw the weather picked for a stage over its matches. Off, every stage \
     is drawn as it is.";

/// The name of your own record in a match without usernames (the command-line match; the oracle's harness names it
/// so).
pub const LOCAL_PLAYER_NAME: &str = "Player";
/// A bot's level tag on the pre-match cards, in place of the build's "LVL {number}".
pub const BOT_TAG: &str = "BOT";
/// The profile screen's rename (pencil) button's tooltip (the beta has no rename route there: widgets/profile.rs).
pub const CHANGE_NAME: &str = "CHANGE NAME";
/// The home screen's background switch (widgets/home.rs): its tip, before the shown background's name (the names
/// are the player's Game.locres lines).
pub const MENU_BACKGROUND: &str = "Menu Background";
/// The Expert bot, the port's own level above Hard: its entry in the Lab's bot menu and the title of the Arcade's
/// Expert card.
pub const EXPERT: &str = "Expert";
/// Its entry in the custom game's bot difficulty menu (the build's rows read "Very Easy Difficulty" .. "Hard
/// Difficulty").
pub const EXPERT_DIFFICULTY: &str = "Expert Difficulty";
/// The custom lobby's Game Mode item of two teams of up to 2 each (the port's own style: the build's items are
/// 1 vs 1, Teams and Free For All).
pub const VERSUS: &str = "Versus";
/// The pre-match header of an Expert Arcade run (the build's lines read "Arcade - Easy" .. "Arcade - Hard").
pub const ARCADE_EXPERT: &str = "Arcade - Expert";

// ---------- Waves (menu/waves.rs): the mode's tab, its cards and its result page ----------

/// Match Options' tab of the mode (the port's own modes' tab: Waves for now).
pub const WAVES: &str = "GAMES";
/// The Arcade tab's label, in place of the build's.
pub const ARCADE_TAB: &str = "ARCADE";
/// The variants: the cards' titles and the result page's.
pub const WAVES_100: &str = "100 Ring-Outs";
pub const WAVES_ENDLESS: &str = "Endless";
/// The cards' line under the title with no record yet.
pub const WAVES_100_HINT: &str = "Ring out 100 enemies, fast";
pub const WAVES_ENDLESS_HINT: &str = "One life against endless enemies";
/// The cards' line with a record: the best of every fighter, and whose it is.
pub fn waves_card_best(best: &str, fighter: &str) -> String {
    format!("Best: {best} ({fighter})")
}
/// A run's time as the pages show it: minutes, seconds and hundredths, as the match's clock shows it.
pub fn waves_time(seconds: f64) -> String {
    crate::hud::custom_text::waves_clock(seconds, true)
}
/// A count of ring-outs.
pub fn waves_ring_outs(n: u32) -> String {
    if n == 1 { "1 Ring-Out".to_string() } else { format!("{n} Ring-Outs") }
}
/// The result page's title, before the variant.
pub const WAVES_RESULT_TITLE: &str = "Waves";
/// The result page's lines.
pub const WAVES_CLEARED: &str = "Cleared in";
pub const WAVES_FELL: &str = "Rung out at";
pub const WAVES_NEW_RECORD: &str = "NEW RECORD";
pub fn waves_best(fighter: &str, best: &str) -> String {
    format!("{fighter}'s best: {best}")
}
/// The best line with none: 100 Ring-Outs with no cleared run, Endless with no ring-out.
pub const WAVES_NO_BEST: &str = "No cleared run yet";
pub const WAVES_NO_RING_OUTS: &str = "No ring-outs yet";
/// The result page's buttons.
pub const WAVES_PLAY_AGAIN: &str = "Play Again";
pub const WAVES_BACK: &str = "Back";

// ---------- online: the words of the codes the net service sends (online_text.rs maps a code to one) ----------

/// The Settings panel's section of the port's own settings: its tab on the section bar and its page's title.
pub const CLASSIC_SECTION: &str = "CLASSIC";
pub const CLASSIC_TITLE: &str = "Classic";
/// The Classic page's rows (Settings > Classic): chat in online matches, the online list and party invites.
pub const CHAT_SETTING: &str = "Chat in Match";
pub const CHAT_SETTING_TOOLTIP: &str = "Show the chat of online matches: the messages at the players' portraits, and the chat box on Enter (all) or Shift+Enter (team).";
pub const ONLINE_LIST_SETTING: &str = "Show Me in the Online List";
pub const ONLINE_LIST_SETTING_TOOLTIP: &str =
    "List you in other players' Online list (your name, icon and whether you are in a match), so they can invite you.";
pub const INVITES_SETTING: &str = "Invites";
pub const INVITES_SETTING_TOOLTIP: &str =
    "Let other players invite you to their party or their custom game. Off: their invites do not reach you.";
/// The social panel's list header: the relay's online players (the build's line there reads online WB friends).
pub const ONLINE_LIST_HEADER: &str = "Online Players";
pub const ONLINE_LIST_NO_APP: &str = "The online list needs the app.";
pub const ONLINE_LIST_NO_ANSWER: &str = "The online list could not be fetched. Try again in a moment.";
/// The custom game browser's answers with no net service and with no answer in time.
pub const BROWSE_NO_APP: &str = "online play needs the app";
pub const BROWSE_NO_ANSWER: &str = "the online process did not answer";
/// The custom game browser's line when a search found no lobby and has no reason to give (the port's own line, in place of the build's plain "None").
pub const BROWSE_EMPTY: &str = "No custom games found.";
/// The line under it.
pub const BROWSE_EMPTY_HINT: &str = "Make one with CREATE LOBBY, or join a friend's with ENTER ROOM CODE";
/// A party's queue: the main menu's note when the other member's page left the search, Match Options' Confirm on a
/// member's page, and the notes of a party's join or search that failed.
pub const PARTY_LEFT: &str = "{username} left the queue.";
pub const PARTY_LEADER_QUEUES: &str = "The Party Leader Picks the Mode";
pub const PARTY_REFUSED: &str = "Your party could not join this queue. Please matchmake again.";
pub const PARTY_SEARCH_ENDED: &str = "Your party's search ended. Please matchmake again.";
/// The match chat's channel on the input and the log's tags.
pub const CHAT_TO_TEAM: &str = "To (TEAM):";
pub const CHAT_TO_ALL: &str = "To (ALL):";
pub const CHAT_TAG_TEAM: &str = "[TEAM]";
pub const CHAT_TAG_ALL: &str = "[ALL]";
/// The names of the backends in a reason.
pub const BACKEND_NAME_RELAY: &str = "the relay";
pub const BACKEND_NAME_EPIC: &str = "Epic";
pub const BACKEND_NAME_LAN: &str = "LAN";
/// A backend's reasons for being off (sessions.ts whyOff, signin.ts).
pub const OFF_WHY_OFF: &str = "off";
pub const OFF_WHY_NOT_ON: &str = "{backend} is not turned on in the launcher";
pub const OFF_WHY_SIGNING_IN: &str = "signing in to Epic Online Services";
pub const OFF_WHY_CONNECTING: &str = "connecting to the relay at {address}";
pub const OFF_WHY_SIGN_IN_CHANGED: &str = "the sign-in to {backend} changed";
pub const OFF_WHY_LAN_FAILED: &str = "LAN did not start";
pub const OFF_WHY_NOT_INSTALLED: &str = "the online files are missing from this install";
pub const OFF_WHY_NOT_SET_UP: &str = "not set up in this dev run (MVS_EOS_DLL and MVS_EOS_CREDENTIALS are not set)";
pub const OFF_WHY_RETRYING: &str = "{text} (trying again in {in})";
pub const OFF_WHY_SETTINGS_CHANGED: &str = "the online settings changed";
pub const OFF_WHY_TURNED_OFF: &str = "turned off in the online settings";
pub const OFF_WHY_LAN_PORT: &str = "the LAN port changed";
pub const OFF_WHY_LAN_SETTING: &str = "the LAN setting changed";
/// The relay proved another key than the one expected (OffWhy::RelayKey): the release's own relay, a relay the
/// player chose.
pub const OFF_WHY_RELAY_KEY_RELEASE: &str = "the relay did not prove the key this version of the game expects, so it may not be the game's server (trying again in {in})";
pub const OFF_WHY_RELAY_KEY_KNOWN: &str = "the relay proved another key than when you last played on it, so it may not be the same server; if its owner changed it, click Trust new key in the launcher's Online settings (trying again in {in})";
/// Why a text is not a lobby code (codes.ts, direct-code.ts).
pub const CODE_EMPTY: &str = "there is no lobby code";
pub const CODE_UNKNOWN_KIND: &str =
    "that is not a lobby code this app can read (mistyped, or made by a newer version of the app)";
pub const CODE_MISTYPED: &str = "that lobby code is mistyped (a character is wrong, missing or extra)";
pub const CODE_VERSION: &str = "that lobby code is of another version ({v}): one of the two apps needs an update";
pub const CODE_SPELLED: &str = "that lobby code is not written the way its host writes it: copy it from the host again";
pub const DIRECT_CODE_MISTYPED: &str = "that direct code is mistyped (a character is wrong, missing or extra)";
pub const DIRECT_CODE_VERSION: &str =
    "that direct code is of another version ({v}): one of the two apps needs an update";
pub const DIRECT_CODE_OUTSIDE: &str = "that direct code names an address outside a local network";
/// A direct join's refusals (direct.ts).
pub const DIRECT_CANCELLED: &str = "cancelled";
pub const DIRECT_HOST_REFUSED: &str = "the host refused the join: {why}";
pub const DIRECT_WRONG_HOST: &str = "the host is not the one its code names";
pub const DIRECT_UNREACHABLE: &str = "the host could not be reached: a network error ({each})";
/// More session ends (sessions.ts).
pub const CLOSED_BAD_GUEST_PACKET: &str = "bad packet";
pub const CLOSED_PARTY_ENDED: &str = "the party ended";
pub const CLOSED_PARTY_ENDED_BY: &str = "the party ended: ";
pub const CLOSED_PARTY_LOBBY_CLOSED: &str = "the party lobby closed: ";
pub const CLOSED_QUEUE_MOVED: &str = "the queue moved on";
pub const CLOSED_QUEUE_UNMATCHED: &str = "the queue found a match without you";
/// The status's reason: no backend has said one yet.
pub const STATUS_SIGNING_IN: &str = "signing in to online play";
/// A session or browse refused for online play being off: the prefix of the status's reason.
pub const ONLINE_OFF: &str = "online play is off: ";
pub const NO_QUEUE: &str = "the queue needs the relay or Epic, and neither is signed in (LAN has no queue): host a custom lobby, or turn on the relay or Epic in the launcher";
pub const LIST_RELAY_OFF: &str =
    "the online list is the relay's, and the relay is not connected ({why}): Epic and LAN have none";
pub const LIST_NO_LIST: &str = "this relay has no online list (an older relay)";
pub const LIST_FAILED: &str = "the relay did not give the online list: ";
/// A backend's failed search of the public lobbies ({name} the backend's, {why} its own words); LAN's is
/// '<Name>: <why>' (the port it could not listen on).
pub const SEARCH_FAILED: &str = "the search on {name} failed: {why}";
/// Why a session is over (ClosedWhy).
pub const CLOSED_LEFT: &str = "left";
pub const CLOSED_REPLACED: &str = "replaced";
pub const CLOSED_STOPPED: &str = "the net process stopped";
pub const CLOSED_NO_SESSION: &str = "no such session";
pub const CLOSED_NOT_RELAYED: &str = "Epic could not keep this match relayed: ";
pub const CLOSED_BACKEND_OFF: &str = "{backend} is off: {why}";
pub const CLOSED_RELAY_LOST: &str = "the link to the relay was lost: ";
pub const CLOSED_MAKE_FAILED: &str = "the lobby could not be made: ";
pub const CLOSED_JOIN_FAILED: &str = "the lobby could not be joined: ";
pub const CLOSED_NO_HOST: &str = "the lobby has no host";
pub const CLOSED_HOST_SILENT: &str = "the host did not answer";
pub const CLOSED_BAD_PACKET: &str = "a bad packet from the host";
pub const CLOSED_HOST_CLOSED: &str = "the host closed the link";
pub const CLOSED_HOST_LEFT: &str = "the host left";
pub const CLOSED_KICKED: &str = "kicked";
pub const CLOSED_LOBBY_CLOSED: &str = "the lobby closed";
pub const CLOSED_LOBBY_GONE: &str = "the lobby closed: ";
pub const CLOSED_HOST_LOST: &str = "the link to the host was lost";
pub const CLOSED_HOST_LINK_LOST: &str = "the link to the host was lost: ";
pub const CLOSED_DIRECT_STOPPED: &str = "the direct host stopped: ";
pub const CLOSED_SEND_FAILED: &str = "the link to the host failed";
pub const CLOSED_PARTY_MAKE_FAILED: &str = "the party could not be made: ";
pub const CLOSED_NO_LEADER: &str = "the party has no leader";
pub const CLOSED_PARTY_JOIN_FAILED: &str = "the party could not be joined: ";
pub const CLOSED_LEADER_SILENT: &str = "the party leader did not answer";
pub const CLOSED_LEADER_LEFT: &str = "the party leader left";
pub const CLOSED_LEADER_LOST: &str = "the link to the party leader was lost";
/// Why a join by a code failed (JoinWhy).
pub const JOIN_NO_DIRECT: &str = "direct play is not set up in this app";
pub const JOIN_GONE: &str = "the lobby is gone (its host closed it, or the code is old)";
pub const JOIN_FULL: &str = "the lobby is full";
pub const JOIN_EPIC_OFF: &str = "the lobby is on Epic Online Services, and this app is not signed in to Epic ({why})";
pub const JOIN_NO_DEFAULT_RELAY: &str = "its code names the release's relay, and this app has none";
pub const JOIN_SHORT_OTHER_RELAY: &str = "a short code names a lobby on the release's relay, and this app uses another";
pub const JOIN_RELAY_OFF: &str = "its relay ({address}) is not connected: {why}";
pub const JOIN_NO_RELAY_LINK: &str = "a link to another relay is not set up in this app";
pub const JOIN_RELAY_NOT_TAKEN: &str = "the relay at {address} was not taken";
pub const JOIN_RELAY_REFUSED: &str = "the relay at {address} did not take the link: ";
/// Why a party join failed (PartyJoinWhy).
pub const PARTY_JOIN_NO_INVITE: &str = "no party invite had that code";
pub const PARTY_JOIN_NOT_RELAY: &str = "its code names no relay lobby";
pub const PARTY_JOIN_OTHER_RELAY: &str = "its relay ({address}) is not this app's";
pub const PARTY_JOIN_THE_DEFAULT: &str = "the default";
pub const PARTY_JOIN_RELAY_OFF: &str = "the relay is not connected: {why}";
pub const PARTY_JOIN_NOT_INVITER: &str = "its leader is not who invited this player";
/// The session's question about a relay not played on before, and its two buttons.
pub const ASK_NEW_RELAY: &str =
    "This lobby is on the relay at {address}, which you have not played on before. Join it through that relay?";
/// The session's question about a relay played on before that now proves another key.
pub const ASK_RELAY_KEY_CHANGED: &str = "The relay at {address} proved another key than when you last played on it: its owner may have changed it, or it may not be the same server. Join it through that relay and trust its new key?";
pub const ASK_YES: &str = "Join";
pub const ASK_NO: &str = "Cancel";
/// The notes of the game: another protocol on the server, and an invite that was not sent.
pub const PROTOCOL_DIFFERS: &str =
    "This server runs another version of the game's online protocol. Update the game, or pick another server";
/// A join of a lobby a player's game hosts (Epic, a direct code) that plays another version of the game.
pub const HOST_PROTOCOL_DIFFERS: &str =
    "The host plays another version of the game. Update your game, or ask the host to update theirs";
/// The queue's close when matchmaking's server runs another version and Epic is not signed in.
pub const QUEUE_RELAY_VERSION: &str =
    "Matchmaking's server runs another version of the game. Update the game, or wait for the server's update";

// ---------- the pre-match screen's notes (app/custom-pre-match.ts, protocol/online.ts COMPAT_MISSING_NOTE) ----------

pub const PM_ERROR: &str = "An error has occurred. Please matchmake again.";
pub const PM_LEFT: &str = "A player has disconnected.";
pub const PM_LEFT_NAMED: &str = "{username} has disconnected";
// ---- the online lobby (menu/lobby/net.rs, widgets/lobby_chat.rs, custom_game.rs, custom_browser.rs) ----

/// The lobby's chat: the input's hint, the notes of a player who came in or went.
pub const CHAT_LOBBY_HINT: &str = "Press Enter to chat";
pub const CHAT_JOINED: &str = "joined the lobby";
pub const CHAT_LEFT: &str = "left the lobby";
/// The lobby page's top buttons: the code's and the settings' labels.
pub const COPY_ROOM_CODE: &str = "COPY ROOM CODE";
/// (the port's own) The note shown when COPY ROOM CODE put the code on the clipboard.
pub const ROOM_CODE_COPIED: &str = "Room code copied to the clipboard";
/// (the port's own) A lobby slot's ready tag under the player's name.
pub const SLOT_READY: &str = "READY";
pub const SLOT_NOT_READY: &str = "NOT READY";
/// (the port's own) The invite modal's one list: every online player (the port has no friends).
pub const ONLINE_PLAYERS: &str = "ONLINE PLAYERS";
/// (the port's own) The empty line of the social panel's online list and of the invite modal (the build's names friends).
pub const NO_PLAYERS_ONLINE: &str = "No players are currently online";
/// (the port's own) The invite modal's empty block: its title and its hint (the build's name friends).
pub const NO_PLAYERS_AVAILABLE: &str = "NO PLAYERS AVAILABLE";
pub const INVITE_HINT: &str = "Players can only be invited if they are online and not already in a party.";
pub const ROOM_SETTINGS: &str = "ROOM SETTINGS";
/// The custom game browser's buttons.
pub const ENTER_ROOM_CODE: &str = "ENTER ROOM CODE";
pub const CREATE_LOBBY: &str = "CREATE LOBBY";
/// The lobby's notes (the TS's notification texts for what a lobby does).
pub const NOTE_NEW_LEADER: &str = "You are now leader!";
pub const NOTE_PLAYER_KICKED: &str = "Player kicked from custom game";
pub const NOTE_KICKED: &str = "You have been kicked";
pub const LOST_CONNECTION: &str = "Lost connection to the server";
/// lobby.error codes (host/index.ts QUEUED_SELF, NO_LOBBY, LOBBY_FULL; protocol/online.ts COMPAT_MISSING_NOTE,
/// COMPAT_NOTE).
pub const LOBBY_QUEUED_SELF: &str = "Leave matchmaking first";
pub const LOBBY_NO_LOBBY: &str = "The lobby no longer exists";
pub const LOBBY_FULL: &str = "The lobby is full";
pub const COMPAT_MISSING: &str =
    "Your game could not tell the server its game data version. Reload the page and try again";
pub const COMPAT_DIFFERS: &str = "Your game data differs from this lobby's (another game version or another import). Update the game and import again, then try again";
/// compatNote with the other player's name: `{name}` is theirs.
pub const COMPAT_MINE_OLDER: &str = "Your game is older than {name}'s. Update it, then try again";
pub const COMPAT_THEIRS_OLDER: &str = "{name} has an older version of the game and has to update it";
/// A lobby's code with no relay to name (sessions.ts codeOn), after the make's lead; a backend's answer of another
/// kind (the port's own words).
pub const CODE_ON_NO_RELAY: &str = "the relay's address is not in the online config";
pub const CLOSED_BAD_ANSWER: &str = "the online service's answer could not be read";
/// Why a LAN lobby's direct host did not start (direct.ts openDirectHost), after the make's lead: `{file}` the key's
/// file, `{why}` the system's reason, `{first}` and `{last}` the ports tried.
pub const HOST_START_KEY_READ: &str = "the relay key {file} could not be read: {why}";
pub const HOST_START_KEY_WRITE: &str = "the relay key {file} could not be written: {why}";
pub const HOST_START_NO_NETWORK: &str = "this PC is on no network (it has no address on a local network)";
pub const HOST_START_CANNOT_LISTEN: &str = "it cannot listen";
pub const HOST_START_CANNOT_LISTEN_WHY: &str = "it cannot listen: {why}";
pub const HOST_START_PORTS_IN_USE: &str = "ports {first} to {last} are all in use";
pub const HOST_START_THREAD_STOPPED: &str = "the direct host's thread stopped";
pub const HOST_START_OWN_REFUSED: &str = "the host's own player was refused: {why}";
/// A backend's reason for a failed call (mvs_net::fail::NetFail), after a lead ("the lobby could not be made: ").
pub const FAIL_HOST_CLOSED: &str = "the direct host has closed";
pub const FAIL_UNWRITABLE: &str = "a request that cannot be written";
pub const FAIL_RELAY_CLOSED: &str = "the relay connection is closed";
pub const FAIL_RELAY_FULL: &str = "relay full";
pub const FAIL_LOBBY_UNREAD: &str = "the lobby could not be read";
/// `{code}` the backend's result name (EOS_Lobby_TooManyPlayers).
pub const FAIL_CODE: &str = "{code}";
/// A reason with no words of the game's: the log holds the backend's own.
pub const FAIL_OTHER: &str = "the online service refused it (see the log)";
/// Why a lobby's code cannot be written (codes.ts encodeLobbyCode, direct-code.ts encodeDirectCode), after the
/// make's lead: `{lobby}` the lobby's id, `{relay}` the relay's address, `{address}` the host's, `{port}` its port.
pub const CODE_MAKE_DIRECT_KIND: &str = "a direct lobby code starts with d";
pub const CODE_MAKE_EPIC_ID: &str = "a lobby code cannot hold the EOS lobby id {lobby}";
pub const CODE_MAKE_RELAY_ID: &str = "a lobby code cannot hold the relay lobby id {lobby}";
pub const CODE_MAKE_NO_DEFAULT_RELAY: &str = "a lobby code of the default relay needs one: this app has none";
pub const CODE_MAKE_RELAY_ADDRESS: &str = "a lobby code cannot hold the relay address {relay}";
pub const CODE_MAKE_DIRECT_ADDRESS: &str = "a direct code cannot hold the address {address}";
pub const CODE_MAKE_DIRECT_NO_ADDRESS: &str = "a direct code needs an address";
pub const CODE_MAKE_DIRECT_PORT: &str = "a direct code cannot hold the port {port}";
pub const CODE_MAKE_DIRECT_FINGERPRINT: &str = "a direct code needs a 16-digit key fingerprint";
pub const CODE_MAKE_DIRECT_LOBBY: &str = "a direct code needs a lobby id of l and 20 hex digits";

// Why online play is off (OfflineWhy), one wording for both lines that say it: after "Offline: " on the menus' line,
// after OFFLINE on the custom lobby's connection line. Three words at most (the lobby's line is a label), and none
// repeats the state before it.
pub const WHY_CHECKING: &str = "Checking the game";
pub const WHY_SIGNING_IN: &str = "Connecting";
pub const WHY_UPDATE: &str = "Update needed";
pub const WHY_IMPORT: &str = "Game files outdated";
pub const WHY_SELF_CHECK: &str = "Game check failed";
pub const WHY_TURNED_OFF: &str = "Turned off";
pub const WHY_NOT_REACHED: &str = "Server not reached";
pub const WHY_OTHER: &str = "Could not connect";

// The menus' one line of online play (OnlineLine): a headline, and for offline a sentence of what to do. No backend
// is named.
pub const LINE_ONLINE: &str = "Online";
pub const LINE_SLOWER: &str = "Online, but matches may lag";
pub const LINE_SLOWER_DO: &str = "A firewall or your network is blocking the game's faster connection, so matches use a slower one. Allowing MVS Classic through your firewall usually fixes this.";
pub const LINE_OFFLINE: &str = "Offline";
pub const LINE_CHECKING_DO: &str = "Online play starts in a moment.";
pub const LINE_SIGNING_IN_DO: &str = "Online play starts in a moment.";
/// {version}: the newer release's.
pub const LINE_UPDATE_DO: &str = "Version {version} is out. Update in the launcher to play online.";
pub const LINE_IMPORT_DO: &str = "Rebuild the game files in the launcher to play online.";
pub const LINE_SELF_CHECK_DO: &str = "This copy of the game would go out of sync in online matches. Rebuild the game files in the launcher, or install the game again.";
pub const LINE_TURNED_OFF_DO: &str = "Turn online play on in the launcher's Settings, under Online.";
pub const LINE_NOT_REACHED_DO: &str = "Check your internet connection. The game keeps trying on its own.";
pub const LINE_OTHER_DO: &str = "Test the connection in the launcher's Settings, under Online.";

// The custom lobby's connection line (menu/connection_line.rs), a status label under the page's title: the state in
// capitals and what the lobby is connected through; for a local lobby why, in one to three words, and what to do as
// the line's tip.
pub const LOBBY_HEAD_ONLINE: &str = "ONLINE";
pub const LOBBY_HEAD_LAN: &str = "LAN";
pub const LOBBY_HEAD_OFFLINE: &str = "OFFLINE";
pub const LOBBY_ON_RELAY: &str = "via Relay";
pub const LOBBY_ON_EPIC: &str = "via Epic";
/// Why a lobby is local, after the state: the lobby's own reasons here, online play's are the `WHY_` words. What
/// to do, the line's tip (`_DO`).
pub const LOBBY_LOCAL_RELAY_VERSION: &str = "Server version differs";
pub const LOBBY_LOCAL_RELAY_VERSION_DO: &str = "Update the game, or wait for the server's update";
pub const LOBBY_LOCAL_CANNOT_HOST: &str = "Server can't host lobbies";
pub const LOBBY_LOCAL_CANNOT_HOST_DO: &str = "Turn on Epic or LAN in the launcher's Settings";
pub const LOBBY_LOCAL_MADE_OFFLINE: &str = "Made before connecting";
pub const LOBBY_LOCAL_MADE_OFFLINE_DO: &str = "Make a new lobby to play online";
pub const LOBBY_LOCAL_TURNED_OFF_DO: &str = "Turn online play on in the launcher's Settings";
pub const LOBBY_LOCAL_SIGNING_IN_DO: &str = "Make a new lobby once connected";
pub const LOBBY_LOCAL_NOT_REACHED_DO: &str = "Check your internet connection";
pub const LOBBY_LOCAL_CHECKING_DO: &str = "Make a new lobby in a moment";
/// {version}: the newer release's.
pub const LOBBY_LOCAL_UPDATE_DO: &str = "Update to {version} in the launcher";
pub const LOBBY_LOCAL_IMPORT_DO: &str = "Rebuild the game files in the launcher";
pub const LOBBY_LOCAL_SELF_CHECK_DO: &str = "Rebuild the game files in the launcher";
pub const LOBBY_LOCAL_OTHER_DO: &str = "Test the connection in the launcher";

/// A match that went out of sync: its report kept for a bug report (nothing is uploaded).
pub const DESYNC_NOTE: &str =
    "The match went out of sync. A report was saved on this PC: add it to a bug report to help fix it.";
pub const OPEN_FOLDER: &str = "OPEN FOLDER";

/// A started online match whose set-up this game could not read: back at the main menu.
pub const MATCH_NOT_STARTED: &str = "The match could not start on your PC.";

// A join link (mvsclassic://join/<code>) that came while online play is held (the gate): it waits, then joins.
pub const LINK_HELD: &str = "The join link waits until online play is on.";

/// The pre-match screen's notice to a player past the far limit on every way of the match's path (pm.path's `far`):
/// the match is still played.
pub const PATH_FAR: &str = "You are far from the other players: this match may lag for you.";

/// The online list's line under a player's name: what they are doing (their presence's status). The build's
/// Game.locres has rich-presence lines ("Lobby", "Matchmaking", "in an online match"), but none in this form.
pub const STATUS_MENUS: &str = "In Menus";
pub const STATUS_LOBBY: &str = "In Lobby";
pub const STATUS_QUEUE: &str = "In Queue";
// The queues a searching player's line names after STATUS_QUEUE ("In Queue: 1v1, FFA").
pub const STATUS_QUEUE_1V1: &str = "1v1";
pub const STATUS_QUEUE_2V2: &str = "2v2";
pub const STATUS_QUEUE_FFA: &str = "FFA";
pub const STATUS_QUEUE_CHAOS: &str = "Chaos";
pub const STATUS_1V1: &str = "In a 1v1 Match";
pub const STATUS_2V2: &str = "In a 2v2 Match";
pub const STATUS_FFA: &str = "In a Free-for-all Match";
pub const STATUS_MATCH: &str = "In a Match";
pub const STATUS_SPECTATING: &str = "Spectating a Match";

// The stage select screen (the port's own; menu/screens/stage_select). A stage's name is its MapData's display name
// from the player's text; these are the screen's own words.
pub const STAGE_SELECT: &str = "Stage Select";
pub const STAGE_WORD: &str = "Stage";
/// The two picks of a stage's look, its time of day (day, sunset, night) and its weather (clear, rain, thunder,
/// snow): each row's name on the screen's top bar and its hint.
pub const TIME_WORD: &str = "Time";
pub const WEATHER_WORD: &str = "Weather";
pub const LAYOUT_WORD: &str = "Layout";
pub const RANDOM_WORD: &str = "Random";
pub const SELECT_WORD: &str = "Select";
pub const PICK_WORD: &str = "Pick";
pub const BACK_WORD: &str = "Back";
/// A rotation's hint: a card ticked or unticked.
pub const TOGGLE_WORD: &str = "Toggle";
/// The button that starts a match from the ticked stages (Local Play).
pub const START_WORD: &str = "Start";
/// The button that gives the ticked stages to a custom game's lobby.
pub const CONFIRM_WORD: &str = "Confirm";
/// The Random card's line: a stage drawn at the pick, or (a rotation) every stage ticked.
pub const RANDOM_META: &str = "Any stage, drawn at the pick";
pub const RANDOM_META_MULTI: &str = "Tick every stage";
/// The time picks' names, in `mvs_protocol::weather::TimePick::ALL`'s order.
pub const TIMES: [&str; 6] = ["Default", "Day", "Sunset", "Night", "Random", "Rave"];
/// The note at the Rave's reveal (the sun picked three times quickly): its title and line.
pub const RAVE_FOUND: &str = "Secret found: Rave";
pub const RAVE_FOUND_LINE: &str = "The disco ball joins the times of day. Drop the beat!";
/// The weather picks' names, in `mvs_protocol::weather::SkyPick::ALL`'s order.
pub const SKIES: [&str; 6] = ["Default", "Clear", "Rain", "Thunder", "Snow", "Random"];
/// A stage's layouts on its tabs.
pub const LAYOUT_STANDARD: &str = "Standard";
pub const LAYOUT_1V1: &str = "1 vs 1";
pub const LAYOUT_PLATFORMS: &str = "Platforms";
pub const LAYOUT_PLATFORMS_1V1: &str = "Platforms 1 vs 1";
pub const LAYOUT_ONE_PLATFORM: &str = "1 Platform";
pub const LAYOUT_TWO_PLATFORMS: &str = "2 Platforms";
pub const LAYOUT_NO_ROOF: &str = "No Roof";
pub const LAYOUT_THREE_PLATFORMS: &str = "3 Platforms";
pub const LAYOUT_THREE_PLATFORMS_1V1: &str = "3 Platforms 1 vs 1";

/// The players a layout takes: "2-4 players", "4 players".
pub fn players_line(min: f64, max: f64) -> String {
    if min == max { format!("{min} players") } else { format!("{min}-{max} players") }
}

/// The card's number in the strip: "Stage 04" and its " / 10".
pub fn stage_number(at: usize, of: usize) -> (String, String) {
    (format!("{STAGE_WORD} {at:02}"), format!("/ {of:02}"))
}

/// The rules line over the stage select screen: the team style, the ring-outs and the time, as given.
pub fn rules_line(parts: &[String]) -> String {
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" \u{00B7} ")
}
pub const RULES_1V1: &str = "1 vs 1";
pub const RULES_2V2: &str = "2 vs 2";
pub const RULES_FFA: &str = "Free for all";
pub const RULES_LAB: &str = "The Lab";
/// A rules line's ring-outs and minutes.
pub fn ringouts(n: i32) -> String {
    if n == 1 { "1 ringout".into() } else { format!("{n} ringouts") }
}
pub fn minutes(n: i32) -> String {
    format!("{n} min")
}

/// The Replays screen (replays.rs): the home screen's button, the page's title, the list's line with no replay, its
/// buttons and the delete confirm.
pub const REPLAYS_BUTTON: &str = "REPLAYS";
pub const REPLAYS_TITLE: &str = "REPLAYS";
pub const REPLAYS_EMPTY: &str = "No replays yet: play a match and it will appear here";
/// The line under it.
pub const REPLAYS_EMPTY_HINT: &str = "Every match is saved here; open the folder to clear old ones";
/// The header's count beside the title.
pub fn replays_count(n: usize) -> String {
    format!("{n} {}", if n == 1 { "REPLAY" } else { "REPLAYS" })
}
/// The details panel's headings.
pub const REPLAY_PLAYERS: &str = "PLAYERS";
pub const REPLAY_LENGTH: &str = "LENGTH";
pub const REPLAY_PLAYED: &str = "PLAYED";
/// The details panel's small line under its facts: the version the replay was made on.
pub fn replay_version(version: &str) -> String {
    format!("Version {version}")
}
/// The panel while no replay is picked.
pub const REPLAY_NONE_PICKED: &str = "Pick a replay to see it here";
pub const REPLAY_WATCH: &str = "WATCH";
pub const REPLAY_DELETE: &str = "DELETE";
pub const REPLAY_SHOW_IN_FOLDER: &str = "SHOW IN FOLDER";
pub const REPLAY_CANCEL: &str = "CANCEL";
pub const REPLAY_DELETE_TITLE: &str = "DELETE REPLAY?";
pub const REPLAY_DELETE_BODY: &str = "The replay goes to the Recycle Bin.";
/// A row's tag: a file this version does not read (not watchable).
pub const REPLAY_OTHER_VERSION: &str = "Made on another version";
/// A row's modes.
pub const REPLAY_VERSUS: &str = "Versus";
pub const REPLAY_CUSTOM: &str = "Custom Game";
pub const REPLAY_LOCAL: &str = "Local Play";
pub const REPLAY_ONLINE: &str = "Online";
pub const REPLAY_WATCHED: &str = "Watched";
/// Between a row's mode and its team style.
pub const REPLAY_DOT: &str = "\u{00B7}";
/// A row's result: a match left before its end, a watched match's winner.
pub const REPLAY_UNFINISHED: &str = "Unfinished";
pub fn replay_won_by(name: &str) -> String {
    if name.is_empty() { "Watched".into() } else { format!("{name} won") }
}

// (Gauntlet) The run's words: the draft's frame and buttons, the end text, and each card's name and one-line effect
// by its catalogue key (`mvs_sim::modes::gauntlet::catalogue::key`). The port's own: no card is in the build.
pub const GAUNTLET_TITLE: &str = "PICK A CARD";
pub const GAUNTLET_REROLL: &str = "Reroll";
pub const GAUNTLET_BANISH: &str = "Banish";
pub const GAUNTLET_SKIP: &str = "Skip";
pub const GAUNTLET_BANISH_ASK: &str = "Pick the card to banish";
pub const GAUNTLET_VICTORY: &str = "Victory";
pub const GAUNTLET_BACK: &str = "Back";
pub const GAUNTLET_AGAIN: &str = "Play Again";
pub const GAUNTLET_SCORE: &str = "Score";
pub const GAUNTLET_HINT: &str = "Left / Right choose    Enter take    R reroll    B banish    S skip";
pub const GAUNTLET_CURSED: &str = "CURSED";
pub const GAUNTLET_EVOLUTION: &str = "EVOLUTION";
pub const GAUNTLET_SHOP: &str = "SHOP";
pub const GAUNTLET_CONTINUE: &str = "Continue";
/// A button with the count it has left.
pub fn gauntlet_button(label: &str, n: u32) -> String {
    format!("{label} ({n})")
}
/// The skip button: the gold a skip gives.
pub fn gauntlet_skip(gold: u32) -> String {
    format!("{GAUNTLET_SKIP} (+{gold} gold)")
}
/// The draft's banked picks beyond the one open.
pub fn gauntlet_picks(n: u32) -> String {
    match n {
        0 | 1 => String::new(),
        2 => "1 more pick banked".to_owned(),
        n => format!("{} more picks banked", n - 1),
    }
}
/// A card's level line: the level the pick gives.
pub fn gauntlet_level(level: u8, max: u8) -> String {
    if max <= 1 { String::new() } else { format!("Level {level} / {max}") }
}
/// The end text of a run that fell.
pub fn gauntlet_fell(wave: u32) -> String {
    format!("Fell on wave {wave}")
}
pub fn gauntlet_score(score: u32) -> String {
    format!("{GAUNTLET_SCORE} {score}")
}

/// A card's name by its key; the key itself for one with none here.
pub fn gauntlet_card_name(key: &str) -> &str {
    match key {
        "heavy_fists" => "Heavy Fists",
        "sky_splitter" => "Sky Splitter",
        "launch_pad" => "Launch Pad",
        "meteor_arm" => "Meteor Arm",
        "hot_shot" => "Hot Shot",
        "far_reach" => "Far Reach",
        "long_shot" => "Long Shot",
        "home_run" => "Home Run",
        "uppercut" => "Uppercut",
        "bully" => "Bully",
        "pile_on" => "Pile On",
        "armor_breaker" => "Armor Breaker",
        "desperado" => "Desperado",
        "wrecker" => "Wrecker",
        "combo_starter" => "Combo Starter",
        "finisher" => "Finisher",
        "spec_ops" => "Spec Ops",
        "thick_skin" => "Thick Skin",
        "anchor" => "Anchor",
        "back_off" => "Back Off",
        "shields_up" => "Shields Up",
        "dodge_armor" => "Dodge Armor",
        "mirror_dodge" => "Mirror Dodge",
        "projectile_ward" => "Projectile Ward",
        "armored_start" => "Armored Start",
        "triple_jump" => "Triple Jump",
        "moon_boots" => "Moon Boots",
        "fleet_foot" => "Fleet Foot",
        "air_show" => "Air Show",
        "feather_fall" => "Feather Fall",
        "dodge_frenzy" => "Dodge Frenzy",
        "refresher" => "Refresher",
        "quick_draw" => "Quick Draw",
        "ability_frenzy" => "Ability Frenzy",
        "big_brain" => "Big Brain",
        "hit_refund" => "Hit Refund",
        "dodge_refund" => "Dodge Refund",
        "hex_refund" => "Hex Refund",
        "quick_charge" => "Quick Charge",
        "overcharge" => "Overcharge",
        "deep_pockets" => "Deep Pockets",
        "firestarter" => "Firestarter",
        "frost_shot" => "Frost Shot",
        "static_shot" => "Static Shot",
        "freeze_touch" => "Freeze Touch",
        "chain_lightning" => "Chain Lightning",
        "burning_combo" => "Burning Combo",
        "collateral" => "Collateral",
        "vampires_kiss" => "Vampire's Kiss",
        "ring_out_snack" => "Ring-Out Snack",
        "send_off" => "Send-Off",
        "momentum" => "Momentum",
        "bounty_hunter" => "Bounty Hunter",
        "scholar" => "Scholar",
        "lucky" => "Lucky",
        "shadow_partner" => "Shadow Partner",
        "helper_tv" => "Helper TV",
        "pie_tin" => "Pie Tin",
        "demolition" => "Demolition",
        "supply_drop" => "Supply Drop",
        "snowfall" => "Snowfall",
        "giant_growth" => "Giant Growth",
        "afterimage" => "Afterimage",
        "orbit" => "Orbit",
        "gravity_well" => "Gravity Well",
        "shockwave_landing" => "Shockwave Landing",
        "rage_engine" => "Rage Engine",
        "grappler" => "Grappler",
        "summoner" => "Summoner",
        "glass_cannon" => "Glass Cannon",
        "featherweight_pact" => "Featherweight Pact",
        "blood_price" => "Blood Price",
        "bounty_board" => "Bounty Board",
        "miniature_me" => "Miniature Me",
        "overclock" => "Overclock",
        "thunder_god" => "Thunder God",
        "avalanche" => "Avalanche",
        "wrecking_crew" => "Wrecking Crew",
        "blood_moon" => "Blood Moon",
        "perpetual_motion" => "Perpetual Motion",
        "event_horizon" => "Event Horizon",
        "army_of_me" => "Army of Me",
        k => k,
    }
}

/// A card's one-line effect by its key (the plan's table, the levels as "a / b / c"); empty for a key with none here.
pub fn gauntlet_card_effect(key: &str) -> &'static str {
    match key {
        "heavy_fists" => "Ground melee hits deal x1.05 / 1.1 / 1.15 damage.",
        "sky_splitter" => "Air melee hits deal x1.05 / 1.1 / 1.15 damage.",
        "launch_pad" => "Ground melee hits launch farther, more each level.",
        "meteor_arm" => "Air melee hits launch farther, more each level.",
        "hot_shot" => "Your projectiles hit harder.",
        "far_reach" => "Your projectiles launch farther.",
        "long_shot" => "Thrown hits from 1000+ away deal more.",
        "home_run" => "Sideways hits deal more, stacking as you land them.",
        "uppercut" => "Upward hits deal more, stacking as you land them.",
        "bully" => "Hits on the enemy with the most damage deal more.",
        "pile_on" => "Enemies in hitstun take x1.05 / 1.1 / 1.15 damage.",
        "armor_breaker" => "Charged hits break armor.",
        "desperado" => "A lot more damage while your own damage is high.",
        "wrecker" => "Every attack breaks armor.",
        "combo_starter" => "Hitstun lasts x1.1 / 1.2 / 1.3 longer.",
        "finisher" => "+25% launch on enemies at 100+ damage.",
        "spec_ops" => "Specials deal x1.15 / 1.25 / 1.35 damage.",
        "thick_skin" => "Damage taken x0.94 / 0.88 / 0.82.",
        "anchor" => "Launch taken x0.9 / 0.8 / 0.7.",
        "back_off" => "A hit you take gives back 3 / 5 / 8 damage.",
        "shields_up" => "50 grey health after 4 s without being hit.",
        "dodge_armor" => "Armor for 1 s after a dodge, 3 s at level 2.",
        "mirror_dodge" => "A dodge reflects projectiles.",
        "projectile_ward" => "Blocks a projectile every few seconds.",
        "armored_start" => "An armor token at the start of each wave.",
        "triple_jump" => "One more jump.",
        "moon_boots" => "Jump higher.",
        "fleet_foot" => "Run speed x1.05 / 1.1 / 1.15.",
        "air_show" => "Unlimited air specials.",
        "feather_fall" => "Lower gravity for you.",
        "dodge_frenzy" => "Air dodges are not spent.",
        "refresher" => "A ring-out refreshes your specials.",
        "quick_draw" => "Cooldowns x0.9 / 0.8 / 0.7.",
        "ability_frenzy" => "Cooldowns x0.1 for 6 s after a ring-out.",
        "big_brain" => "A big head, and cooldowns x0.25.",
        "hit_refund" => "A hit trims your cooldowns.",
        "dodge_refund" => "A dodge trims your cooldowns.",
        "hex_refund" => "Hitting a debuffed enemy trims your cooldowns.",
        "quick_charge" => "Charge rate x1.25 / 1.5 / 2.",
        "overcharge" => "Charged hits freeze.",
        "deep_pockets" => "One more ammo on an ability.",
        "firestarter" => "Projectiles mark; a melee hit on a mark sets fire.",
        "frost_shot" => "Your projectiles chill.",
        "static_shot" => "The next projectile after you land shocks.",
        "freeze_touch" => "Every 3rd hit freezes.",
        "chain_lightning" => "Every 3rd combo hit shocks two enemies within 500.",
        "burning_combo" => "The 5th hit of a combo sets the enemy on fire.",
        "collateral" => "A launched enemy hurts those it hits.",
        "vampires_kiss" => "Heal 10 / 20 / 30% of the damage you deal.",
        "ring_out_snack" => "Heal 4 / 7 / 10 per ring-out.",
        "send_off" => "A ring-out bursts where it happens.",
        "momentum" => "+3% damage per ring-out in the last 6 s, up to 5 stacks.",
        "bounty_hunter" => "Gold +20 / 40 / 60%.",
        "scholar" => "XP +20 / 40 / 60%.",
        "lucky" => "Better cards, more chests.",
        "shadow_partner" => "A tiny copy of you fights on your side.",
        "helper_tv" => "A helper drops in every wave.",
        "pie_tin" => "Start each wave holding a pie.",
        "demolition" => "Dynamite and mines join the item drops.",
        "supply_drop" => "Items drop twice as often, and Heal Large joins.",
        "snowfall" => "Snowballs and the Bounce Pad join the item drops.",
        "giant_growth" => "Grow a step for every 5 ring-outs.",
        "afterimage" => "A dodge leaves an afterimage that bursts after 0.4 s.",
        "orbit" => "Two rocks circle you and hurt on touch.",
        "gravity_well" => "A ring-out leaves a 3 s pull on enemies.",
        "shockwave_landing" => "A fast-fall landing sends out a shockwave.",
        "rage_engine" => "Rage builds x1.5 and lasts longer.",
        "grappler" => "Throws and holds deal more.",
        "summoner" => "Your minions take less and deal more.",
        "glass_cannon" => "Damage dealt x1.35, damage taken x1.35.",
        "featherweight_pact" => "Launch dealt x1.3, but you are lighter.",
        "blood_price" => "Healing halved, damage x1.25.",
        "bounty_board" => "Enemies deal double damage, gold x2.",
        "miniature_me" => "Small, light and fast, with more air control.",
        "overclock" => "Cooldowns x0.5, but every special costs 3 damage.",
        "thunder_god" => "Every hit shocks, and chains reach 3.",
        "avalanche" => "A frozen enemy that is hit bursts ice around it.",
        "wrecking_crew" => "The ring-out burst launches its victims at others.",
        "blood_moon" => "Double lifesteal while your damage is high.",
        "perpetual_motion" => "A ring-out resets every cooldown.",
        "event_horizon" => "The gravity well bursts when it ends.",
        "army_of_me" => "Two partners, sharing Momentum.",
        _ => "",
    }
}

// (Gauntlet) The run's second set of words: the card's frame (rarity, tag and evolution lines), the chest's floor,
// the shop, the end page, the HUD's event card and the elites' names, each by the sim's word key (`Event::key`,
// `Elite::key`, `Theme::key`, `EnemyTier::key`, `Stock::key`). The port's own: the build has none.
pub const GAUNTLET_CHANGE: &str = "Change Fighter";
pub const GAUNTLET_SOLD: &str = "SOLD";
pub const GAUNTLET_GOLD: &str = "Gold";
pub const GAUNTLET_NEW_BEST: &str = "New best";
pub const GAUNTLET_VICTORY_BODY: &str = "Every wave cleared";
pub const GAUNTLET_YOUR_BUILD: &str = "Your build";
pub const GAUNTLET_NO_BUILD: &str = "No cards yet";
pub const GAUNTLET_SHOP_HINT: &str = "Left / Right choose    Enter buy    C continue";
pub const GAUNTLET_CARD_HINT: &str = "20 waves, build your fighter";
pub const GAUNTLET_PICKER_TITLE: &str = "Gauntlet";
pub const GAUNTLET_CHEST: &str = "CHEST";
pub const GAUNTLET_EVENT: &str = "EVENT";
pub const GAUNTLET_NOT_ENOUGH: &str = "Not enough gold";

/// The title of a draft a chest or a shop opened: the lowest rarity it holds.
pub fn gauntlet_floor(r: mvs_sim::modes::gauntlet::catalogue::Rarity) -> String {
    format!("{}: {} or better", GAUNTLET_CHEST, gauntlet_rarity(r))
}

/// A rarity's name (the card's top line).
pub fn gauntlet_rarity(r: mvs_sim::modes::gauntlet::catalogue::Rarity) -> &'static str {
    use mvs_sim::modes::gauntlet::catalogue::Rarity;
    match r {
        Rarity::Common => "Common",
        Rarity::Rare => "Rare",
        Rarity::Epic => "Epic",
        Rarity::Legendary => "Legendary",
        Rarity::Cursed => "Cursed",
        Rarity::Evolution => "Evolution",
    }
}

/// A synergy tag's name.
pub fn gauntlet_tag(t: mvs_sim::modes::gauntlet::catalogue::Tag) -> &'static str {
    use mvs_sim::modes::gauntlet::catalogue::Tag;
    match t {
        Tag::Fire => "Fire",
        Tag::Ice => "Ice",
        Tag::Shock => "Shock",
        Tag::Dodge => "Dodge",
        Tag::Air => "Air",
        Tag::Ground => "Ground",
        Tag::Projectile => "Projectile",
        Tag::RingOut => "Ring-out",
        Tag::Gold => "Gold",
        Tag::Ally => "Ally",
        Tag::Cursed => "Cursed",
    }
}

/// A card's tags as its tag line.
pub fn gauntlet_tags(tags: &[mvs_sim::modes::gauntlet::catalogue::Tag]) -> String {
    tags.iter().map(|&t| gauntlet_tag(t)).collect::<Vec<_>>().join("  ")
}

/// The hint on a card that is a part of an evolution: what it fuses with, and into what.
pub fn gauntlet_evolves(with: &str, into: &str) -> String {
    format!("Evolves with {with} into {into}")
}

/// An evolution card's line: the two cards it fuses.
pub fn gauntlet_fuses(a: &str, b: &str) -> String {
    format!("Fuses {a} + {b}")
}

/// A wave event's name by its key.
pub fn gauntlet_event_name(key: &str) -> &str {
    match key {
        "item_rain" => "Item Rain",
        "bomb_rain" => "Bomb Rain",
        "projectile_party" => "Projectile Party",
        "black_hole" => "Black Hole",
        "ice_rink" => "Ice Rink",
        "wind" => "Wind Gusts",
        "rising_lava" => "Rising Lava",
        "low_gravity" => "Low Gravity",
        "featherweight" => "Featherweight",
        "ghosts" => "Ghosts",
        "flood" => "Flood",
        k => k,
    }
}

/// An elite's name (its mutator's) or a boss's, by the tier's key; empty for a plain enemy.
pub fn gauntlet_tier_name(key: &str) -> &str {
    match key {
        "heavy_hitters" => "Heavy Hitters",
        "shields_up" => "Shields Up",
        "ice_charge" => "Ice Charge",
        "freeze_touch" => "Freeze Touch",
        "giant" => "Giant",
        "ability_frenzy" => "Ability Frenzy",
        "double_damage" => "Double Damage",
        "boss" => "Boss",
        _ => "",
    }
}

/// A themed wave's title by its key.
pub fn gauntlet_theme_name(key: &str) -> &str {
    match key {
        "horde" => "Horde",
        "swarm" => "Swarm",
        "giant_pair" => "Giant Pair",
        k => k,
    }
}

/// A shop slot's name by its stock's key (a card's or a relic's own name is its card key's: `gauntlet_card_name`).
pub fn gauntlet_stock_name(key: &str) -> &str {
    match key {
        "reroll" => "Extra Reroll",
        "banish" => "Extra Banish",
        "heal" => "Heal",
        "second_wind" => "Second Wind",
        "relic" => "Relic",
        "card" => "Card",
        k => k,
    }
}

/// A shop slot's effect line by its stock's key.
pub fn gauntlet_stock_effect(key: &str) -> &'static str {
    match key {
        "reroll" => "One more reroll for the run's drafts.",
        "banish" => "One more banish for the run's drafts.",
        "heal" => "Takes damage off you.",
        "second_wind" => "One extra life: a ring-out gives you back your stock once.",
        _ => "",
    }
}

/// A price in gold.
pub fn gauntlet_price(gold: u32) -> String {
    format!("{gold} gold")
}

/// The gold the player holds, on the shop.
pub fn gauntlet_gold(gold: u32) -> String {
    format!("{GAUNTLET_GOLD} {gold}")
}

/// A card's level in the build strip.
pub fn gauntlet_pip(level: u8) -> String {
    format!("L{level}")
}

/// The end page's line for a run that was won.
pub fn gauntlet_won(waves: u32) -> String {
    format!("{GAUNTLET_VICTORY_BODY}: {waves} waves")
}

/// The end page's stats, a (label, value) row each.
pub fn gauntlet_end_rows(
    time: &str,
    s: &mvs_sim::modes::gauntlet::EndStats,
    best_score: u32,
) -> Vec<(&'static str, String)> {
    let mut rows = vec![
        ("Time", time.to_owned()),
        ("Ring-outs", s.ring_outs.to_string()),
        ("Best combo", s.best_combo.to_string()),
        ("Damage dealt", s.damage_dealt.to_string()),
    ];
    if s.elites + s.bosses > 0 {
        rows.push(("Elites / bosses", format!("{} / {}", s.elites, s.bosses)));
    }
    if s.no_hit_waves > 0 {
        rows.push(("No-hit waves", s.no_hit_waves.to_string()));
    }
    if best_score > 0 {
        rows.push(("Best score", best_score.to_string()));
    }
    rows
}

/// A run's clock as "m:ss".
pub fn gauntlet_clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The Waves tab's card line: the fighter's best score and wave.
pub fn gauntlet_card_best(score: u32, wave: u32, who: &str) -> String {
    format!("Best {score}, wave {wave} ({who})")
}

/// The next level's effect of a card: its effect line with each "a / b / c" run of values cut to the one at `level`
/// (1-based, the last value past the run's end).
pub fn gauntlet_level_effect(text: &str, level: u8) -> String {
    let words: Vec<&str> = text.split(' ').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let mut j = i;
        while j + 2 < words.len() && words[j + 1] == "/" {
            j += 2;
        }
        if j == i {
            out.push(words[i].to_owned());
            i += 1;
            continue;
        }
        let n = (j - i) / 2 + 1;
        let at = usize::from(level.max(1) - 1).min(n - 1);
        let sign: String = words[i].chars().take_while(|c| !c.is_ascii_digit()).collect();
        let last = words[j];
        let core = last.trim_end_matches(['.', ',']);
        let stop = &last[core.len()..];
        let percent = core.ends_with('%');
        let item = if at == n - 1 { core } else { words[i + 2 * at] };
        let mut v = item.trim_start_matches(|c: char| !c.is_ascii_digit()).trim_end_matches('%').to_owned();
        if percent {
            v.push('%');
        }
        out.push(format!("{sign}{v}{stop}"));
        i = j + 1;
    }
    out.join(" ")
}

/// The in-game Mods screen (`menu/mods.rs`): the home screen's button, the page's title, controls, and status lines.
pub const MODS_BUTTON: &str = "MODS";
pub const MODS_TITLE: &str = "MODS";
pub const MODS_ALL_ON: &str = "ALL MODS: ON";
pub const MODS_ALL_OFF: &str = "ALL MODS: OFF";
pub const MODS_ADD: &str = "ADD MOD";
pub const MODS_OPEN_FOLDER: &str = "OPEN FOLDER";
pub const MODS_ENABLE: &str = "ENABLE";
pub const MODS_DISABLE: &str = "DISABLE";
pub const MODS_MOVE_UP: &str = "MOVE UP";
pub const MODS_MOVE_DOWN: &str = "MOVE DOWN";
pub const MODS_APPLY: &str = "APPLY NOW";
pub const MODS_CANCEL: &str = "CANCEL";
pub const MODS_DISABLE_ALL: &str = "DISABLE ALL MODS";
pub const MODS_ON: &str = "ON";
pub const MODS_OFF: &str = "OFF";
pub const MODS_NONE_PICKED: &str = "Pick a mod to see its details and files";
pub const MODS_EMPTY: &str = "No mods installed";
pub const MODS_NO_BETA: &str =
    "Beta game folder not found: apply mods from the launcher or point content/local.json at your beta.";
pub const MODS_CHANGES_HEADING: &str = "CHANGES";
pub const MODS_PROBLEMS_HEADING: &str = "NOTES & PROBLEMS";
pub const MODS_FILES_HEADING: &str = "ITS FILES";
pub const MODS_FOLDER_HEADING: &str = "MODS FOLDER";

/// The Mods header count beside the title.
pub fn mods_count(total: usize, on: usize) -> String {
    let unit = if total == 1 { "MOD" } else { "MODS" };
    format!("{total} {unit} \u{00B7} {on} ON")
}

/// A mod row's priority and on/off label.
pub fn mod_slot_label(index: usize, on: bool) -> String {
    format!("#{}  {}", index + 1, if on { MODS_ON } else { MODS_OFF })
}

#[cfg(test)]
mod gauntlet_words_tests {
    use super::gauntlet_level_effect as at;

    #[test]
    fn a_run_of_values_is_cut_to_the_level() {
        let t = "Ground melee hits deal x1.05 / 1.1 / 1.15 damage.";
        assert_eq!(at(t, 1), "Ground melee hits deal x1.05 damage.");
        assert_eq!(at(t, 2), "Ground melee hits deal x1.1 damage.");
        assert_eq!(at(t, 3), "Ground melee hits deal x1.15 damage.");
        assert_eq!(at("Heal 10 / 20 / 30% of the damage you deal.", 2), "Heal 20% of the damage you deal.");
        assert_eq!(at("Gold +20 / 40 / 60%.", 3), "Gold +60%.");
        assert_eq!(at("Damage taken x0.94 / 0.88 / 0.82.", 3), "Damage taken x0.82.");
        assert_eq!(at("A hit you take gives back 3 / 5 / 8 damage.", 1), "A hit you take gives back 3 damage.");
        assert_eq!(at("Cooldowns x0.1 for 6 s after a ring-out.", 2), "Cooldowns x0.1 for 6 s after a ring-out.");
        assert_eq!(
            at("Armor for 1 s after a dodge, 3 s at level 2.", 1),
            "Armor for 1 s after a dodge, 3 s at level 2."
        );
        // (a level past the run's end takes its last value)
        assert_eq!(at("Run speed x1.05 / 1.1 / 1.15.", 9), "Run speed x1.15.");
    }
}
