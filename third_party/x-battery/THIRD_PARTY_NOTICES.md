# Third-party notices

## Current issue protocol corrections

Wireless-Device-Battery-Monitor (BatteryHub), revision `7f78da506cb7bb12904d1a8e988191854e781ede`, GPL-3.0-or-later: `sonix.rs`, `logitech.rs`, `mchose_glw.rs` provide MAX102 admission/query, HID++ voltage and GLW function-config protocol references. Upstream credits the original C++ BatteryHub, SONiX community tools, MCHOSE's M HUB protocol and Solaar.

Solaar, https://github.com/pwr-Solaar/Solaar, revision `e7304c4c451cc9bb4f206a914844525e67856a28`, GPL-3.0-or-later: `lib/logitech_receiver/hidpp20.py`, `estimate_battery_level_percentage` supplies calibration points for our bounded integer interpolation. All derived percentages are marked approximate.

FerrisPulse, https://github.com/Ferris-echo/FerrisPulse, revision `457be39fddfc0f5061bd52c46db587572b35e5e5`: `src/Hardware/MchoseDeviceHelper.cs`, `docs/HARDWARE_PROTOCOLS.md` and K99 V3 records (#68 / #74, credited to MattiaBinotto19) corroborate command05 byte40 and the frozen-on-external-power limitation. Protocol facts only; no C# implementation is copied. Rust transport, admission/checksum checks, instance isolation and synthetic tests are independently maintained. See docs/PROTOCOLS.md for validation limits.

## Further BatteryHub protocol references

Wireless-Device-Battery-Monitor, https://github.com/ferloom/Wireless-Device-Battery-Monitor, revision `7f78da506cb7bb12904d1a8e988191854e781ede`, GPL-3.0-or-later: `src/drivers/nuphy.rs`, `rainy75v2.rs`, `endgame_we.rs`, `compx.rs`, `aula.rs`, `mchose_x9.rs`. Used as protocol documentation for NuPhyIO, Rainy75 V2, Endgame Gear WE split-collection reads, G98 receiver identities and MCHOSE V9 Turbo. The upstream project credits the original C++ BatteryHub authors for NuPhyIO, WOBKEY's WOBHub and issue #1126 contributors for Rainy75 V2, OpenMouse's protocol documentation for Endgame Gear, and HaloBattery / HeadsetControl / contributor seanluo-dev (#1055) for MCHOSE headset research.

X-Battery's transports, descriptor checks, instance pairing, parsers and tests are independently implemented from these protocol facts. No OpenMouse AGPL source implementation was imported or translated. Upstream observations and synthetic fixtures are not this project's hardware acceptance; see docs/PROTOCOLS.md for exact scope and remaining validation.

## Additional MCHOSE protocol references

Wireless-Device-Battery-Monitor: https://github.com/ferloom/Wireless-Device-Battery-Monitor at `7f78da506cb7bb12904d1a8e988191854e781ede`, GPL-3.0-or-later; `aula.rs`, `mchose.rs`, `mchose_a5.rs`, `mchose_g3.rs`, `mchose_modern.rs`. Used as protocol documentation for BY FF02 admission, additional 4D IDs, G3 V2 battery reads, first-generation A5 and selected inverted Feature status families. Upstream credits Jstdi001/MCHOSE-Monitor, z750sasr/mchose-a5-pro-max-web-driver, HeyOkay/HaloBattery, Klegus/mchose-macos, alexfrih/mchose-linux and HifumiDaisuki01/MchoseBatteryTray for protocol research.

The new Rust transports, per-report descriptor checks, instance isolation and lifecycle integration are independently implemented from those facts. One first-generation A5 Ultra regression vector is the public reply documented in upstream issue #1135. Other new fixtures are synthetic and are not hardware acceptance. See docs/PROTOCOLS.md for admitted identities and excluded variants.

## VigilWatt

Repository: https://github.com/evren-oct/vigil-watt
Revision: c97adc389b60b0e945a62cddacbaaace39887723

Protocol parsing/transport research and recorded regression fixtures for THUNDEROBOT ML903 NearLink Se and AKG N9 Hybrid refer to VigilWatt's Thunderobot and Akg modules, tests and hardware documentation. Upstream credits KNA7022 (PR #25) and endermiteDOTcn (PR #44). Our hardware transport, UI and integration are maintained separately. See docs/PROTOCOLS.md for evidence and validation boundaries.

LANGTU T98 protocol research and reconstructed battery prefixes refer to VigilWatt's Langtu module and hardware documentation, credited upstream to YyingnLL / haloneko. The local Rust adapter and lifecycle integration are independently implemented; reconstructed vectors are distinguished from complete recorded frames.

GANSS GS3104T-Pro protocol research and the recorded 97% regression fixture refer to VigilWatt's Ganss module and hardware documentation, credited upstream to luze258 (PR #15). The local adapter extends the existing independently implemented AULA status transport.

Pulsar X2 V2 protocol research and recorded STATUS/POWER fixtures refer to VigilWatt's Pulsar module, tests and hardware documentation. The Rust transport, discovery and lifecycle integration are independently maintained.

Inphic ZHEN protocol research and recorded 85% discharging / 84% charging payloads refer to VigilWatt's Inphic module and hardware documentation. Tests prepend the documented report ID; other transport and lifecycle cases are synthetic.

Inphic IN9 protocol research and the complete 81% discharging / charging-placeholder fixtures refer to VigilWatt's Inphic IN9 module, tests, hardware documentation and contributor YyingnLL's issue #40 capture notes. The Rust adapter, per-device scheduling and lifecycle integration are independently maintained; boundary and transport tests use synthetic cases.

MOJHON GALE2 protocol research and recorded identity/battery fixtures refer to VigilWatt's Mojhon module, hardware documentation and USB capture records. Tests add the documented Windows zero report-ID slot and transfer padding. The Rust adapter and lifecycle integration are independently maintained.

DELUX M900 Pro protocol research and the contributor-recorded 89% discharging / charging vectors refer to VigilWatt’s Delux module, tests and hardware documentation. The Rust read-only transport and per-receiver filter are independently maintained; all other vectors and HID paths are synthetic.

HECATE Wireless Receiver (35BB:D3FB) protocol research and complete STATUS / 50% POWER fixtures refer to VigilWatt’s HecateWireless module, HecateWirelessFrameTests, PulsarCodec and HECATE hardware notes, credited upstream to 22469. The Rust transport, admission checks and lifecycle integration are independently maintained; charging semantics remain unknown and all boundary/interface fixtures are synthetic.

HECATE G5M Pro (35BB:D00B) protocol research and reconstructed status/heartbeat prefixes refer to VigilWatt’s Hecate module, codec tests and HECATE hardware notes, credited upstream to xliu. The Rust adapter and per-receiver query scheduling are independently maintained; zero-filled fixtures are reconstructions, not complete recorded captures.

AULA G9 protocol research and reconstructed status fields refer to VigilWatt’s AulaG9 module, AulaG9L9AndVgnV98Tests and AULA hardware notes, credited upstream to wx2995 (PR #31). The Rust read-only transport and lifecycle integration are independently maintained; zero-filled fixtures are reconstructions, not complete raw captures.

AULA L9 Ultra protocol research and reconstructed status fields refer to VigilWatt’s AulaL9Codec, Aula plugin, AulaG9L9AndVgnV98Tests and AULA hardware notes, credited upstream to wx2995 (PR #31). Local transport and scheduling are independently maintained; fixtures reconstruct documented fields rather than complete raw captures.

MCHOSE A5 V2 Ultra protocol research and the published 100% reply vector refer to VigilWatt’s MchoseA5Codec, MchoseMouseProtocol, codec tests and MCHOSE hardware notes, credited upstream to kaniu. The Rust exact-length transfer, notification gating and lifecycle integration are independently maintained.

Razer Kraken V4 protocol research and complete 63% battery / not-charging replies refer to VigilWatt’s RazerKraken module, codec tests and device notes, credited upstream to kaniu. The Rust alternating query scheduler pairs samples conservatively and preserves the battery measurement time.

MIT License

Copyright (c) 2026 evren

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## zowie-battery-tray & Wireless-Device-Battery-Monitor

- Repository: https://github.com/IgnacioBarb/zowie-battery-tray (MIT License)
- Repository: https://github.com/ferloom/Wireless-Device-Battery-Monitor (GPL-3.0-or-later)

BenQ ZOWIE wireless mouse read-only battery protocol research (DW series `04A5:800A`, U2 `04A5:8008`, and EC-CW series `04A5:8005` / `04A5:8006` report layouts, LED voltage curve, and dock charging heuristic) references public findings from `zowie-battery-tray` and `Wireless-Device-Battery-Monitor`. X-Battery's `src/backends/zowie.rs` transport, descriptor admission, dual-receiver isolation, silent backoff, and lifecycle integration are independently implemented.

## HyperHeadset

Repository: https://github.com/LennardKittner/HyperHeadset
Revision: 45757661fdd7bfcd53601f4ca347c5cf7b505a9d

Cloud II Wireless 20-byte request research uses cloud_ii_wireless_dts.rs. Local Rust transport, descriptor checks and integration are independently maintained.

MIT License

Copyright (c) 2023 Lennard Kittner

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## mouse-battery-tray

Repository: https://github.com/minghao680/mouse-battery-tray
Revision: c94144bdc24bfcabb01badbbcabcf36b30ecdfa3

Inphic 1EA7:0064 protocol and read-before-output ordering refer to MouseBatteryTray.cs. The local adapter uses the existing cancellable Rust HID transport and stricter response validation.

MIT License

Copyright (c) 2026 huanghao680

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Rapoo and ROG protocol references

- Wireless-Device-Battery-Monitor: https://github.com/ferloom/Wireless-Device-Battery-Monitor at `7f78da506cb7bb12904d1a8e988191854e781ede`, GPL-3.0-or-later, `rapoo.rs`. Used for VT3 PRO MAX receiver identity, seven-byte passive status and battery/charge fields.
- G-Helper: https://github.com/seerge/g-helper at `ddece35f5cb3b19b46ad88db1e06d3db036f511f`, GPL-3.0, `Azoth.cs`, `AsusKeyboard.cs` and `PeripheralsProvider.cs`. Used for OMNI pairing, keyboard collection identity and Azoth battery fields.

The local Rust adapters, descriptor admission, scheduling and lifecycle integration are independently implemented. Protocol fixtures are reconstructed synthetic tests, not complete recorded captures or this project's hardware acceptance. No implementation from zbndev/rapoo_battery was imported. See docs/PROTOCOLS.md for scope and validation limits.
