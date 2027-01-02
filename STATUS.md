# What's safe on patch 2.51

List 2.51.8, 2027-01-02. Patch 2.51 came out on 2026-12-08. Confirmed by a launch test on 2026-12-15 (the game started and a new game loaded with the frameworks below): a framework at or above the version below shows green, and an older one shows red.

**Updated for 2.51, with the lowest version to use:** RED4ext 1.32.0, Cyber Engine Tweaks 1.39.0, ArchiveXL 1.29.0, TweakXL 1.13.0, Codeware 1.22.0, Input Loader 0.2.7, Mod Settings 0.2.39. RED4ext 1.31.1 and older don't start on 2.51 (source: [RED4ext issue #171](https://github.com/wopss/RED4ext/issues/171), 2026-12-08).

**Still on 2.5?** Keep RED4ext 1.31.x: 1.32.0 asks for patch 2.51 or newer. From v2.51.1 the app shows it red on 2.5.

**Known problems on 2.51:** Torrent 1.6.0 can crash the game during a loading screen such as a fast travel, so update it to 1.6.1 (source: the maintainer's 2.51 install, 2027-01-02). Drive an Aerial Vehicle 3.5.0 closes the game at launch ("Failed to find the address for the hash"), so remove it until it's updated (source: the maintainer's 2.51 install, 2026-12-14). Mod Settings 0.2.38 and PhotoMode-EX 1.5.0 do the same; use Mod Settings 0.2.39 and PhotoMode-EX 1.5.2 or newer. All The Rigs - Fem V builds made for 2.5 (0.22.0alpha1) aren't loaded by RED4ext on 2.51; its 2.51 build 0.23.1alpha3-fix3 loads and shows OK (source: the maintainer's 2.51 install, 2026-12-23). An AudioXL without `builds/AudioXL_2_51.dll` shows red: install 0.12.0 or newer. All The Rigs - Fem V's rig files left installed without its plugin stretch the female body in character creation: remove the two `atr_player_rig_fem` files.

**Not confirmed for 2.51:** ReFRACT has no release that names 2.51, so it shows gray. redscript, RedFileSystem, Native Settings UI, Audioware, RedData, RedFunctions and Mod Configuration Menu are checked for presence only.

A Dedra Core updated over an older version keeps its old `Map.reds`, which stops every script mod: delete `r6/scripts/DedraCore/Map.reds`, or remove Dedra Core and install it again (source: the maintainer's 2.51 install, 2026-12-17).

**New in the list (2026-12-16):** RedData, RedFunctions, Mod Configuration Menu, All The Rigs - Fem V and New Game+. RED4ext 1.32.1 and New Game+ 1.5.0 loaded on 2.51 (2026-12-17).

**Added 2026-12-20:** RedHttpClient, RedLocations, REDGraph, ACU, Extended Character Creation, CET Window Manager, CET Decluttered, NSG Better Traffic LOD, DismemberRange and Immersive Third Person, all seen loading on 2.51 with RED4ext 1.32.3. On the same install redscript 1.0.5 crashed while compiling and redscript 0.5.32 compiled cleanly; the app can't tell the two apart, so it shows no warning for this (source: the maintainer's 2.51 install, 2026-12-19).

**Added 2026-12-23:** General Shadows Fix and Minor Activities Quest Fixes.

**Added 2026-12-27:** Cosmopolitan Framework, GetTenSO Core, Cosmopolitan Night City, Blur Begone, Torrent and Advanced Pose, from the files they install. RED4ext loaded the plugins of Cosmopolitan Framework 1.2, Blur Begone 2.7.0, Torrent 1.6.0 and Advanced Pose 1.6.0 on 2.51 and redscript compiled without an error (source: the maintainer's 2.51 install, 2026-12-27).

**Added 2027-01-01:** RedLogger, Redscript Config Framework and World Builder, after a clean launch with them on 2.51 (source: the maintainer's 2.51 install, 2027-01-01). Cyber Engine Tweaks 1.40.0 and ArchiveXL 1.29.6 ran in the same launch.

To stay on 2.5 until the frameworks catch up, Steam has it under Properties > Game Versions & Betas.

# What's safe on patch 2.5

Confirmed, 2026-11-04. The list for game build 2.5 passed a launch test: the game ran and closed normally with every listed framework loaded, so mods that match it show as OK.

**Frameworks in the list, with the lowest version known to work on 2.5:** RED4ext 1.31.0, Cyber Engine Tweaks 1.38.0, ArchiveXL 1.28.0, TweakXL 1.12.0, Codeware 1.21.2, Mod Settings 0.2.28, Input Loader 0.2.6. redscript, RedFileSystem, Native Settings UI and Audioware are checked for presence only.

**Known problems on 2.5:** mods made for an older patch that replace the game's sound index files (`sfx_container.opusinfo`, `eventsmetadata.json`) mute menu, footstep, tire and ambient sounds. The app flags them from v1.4.0 (source: the maintainer's 2.5 install, 2026-11-08). ReFRACT needs 1.5.1 or newer: 1.3.0 doesn't load on 2.5 (source: the maintainer's 2.5 install, 2026-11-11). An older Night City Allies doesn't compile on 2.5, and redscript then runs no script mod at all; delete its folder and install the current version (source: the maintainer's 2.5 install, 2026-11-11). WEAVE replaces Equipment-EX's main script with its own copy, so an Equipment-EX update installed after it puts the original back and WEAVE, and Wardrobe UI Improvements with it, can't compile, which stops every script mod. Install WEAVE again after any Equipment-EX update. From v2.1.0 the app flags this before launch, and warns in the pre-install check when an Equipment-EX archive would replace WEAVE's copy. WEAVE also needs RedFunctions (source: the maintainer's 2.5 install, 2026-12-03).

Researched by a Claude agent and reviewed by the maintainer.

**On patch 2.31 (draft, no launch test):** the lowest versions are each framework's first release that names 2.31: RED4ext 1.29.0, Cyber Engine Tweaks 1.37.0, ArchiveXL 1.26.0, Codeware 1.18.0, and TweakXL 1.11.0 (made for 2.3; no release names 2.31). At or above these a framework shows gray, below them red. A framework made for 2.5 or later isn't flagged on 2.31, apart from RED4ext. The newest releases made before 2.5, and so the ones to stay on: RED4ext 1.30.0, Cyber Engine Tweaks 1.37.1, ArchiveXL 1.27.4, TweakXL 1.11.4, Codeware 1.20.5, redscript 0.5.31 (versions read from the files, 2026-12-15).
