# W52AF/W52AG TB-0: card artwork source inventory

Scope: slot-01; inspection of the already-sanitized Windows fixture only, not live Steam data.

- Source: D:/Aurora-Tools/win-ui-fixture/SHA256SUMS.fixture.txt.
- Manifest file SHA-256: d8861265560b8c0558da91f34b0bcaf9dfaf4e0d2f189721726c0daa13c18450.
- Parsed 536 artwork records. The table includes all 54 localized Header/Portrait records, any named 2x Header/Portrait candidates, and the requested 70300/4842880 records.
- W52AF recorded published hashes and existence only. W52AG independently read only the 58 selected sanitized files and recomputed SHA-256. All 58 matched; 0 mismatches.
- W52AG also parsed the actual PNG/JPEG image headers, verified positive dimensions for all selected records and Header/Portrait orientation for the selected card art. No full image decode, visual display, copy, transfer, or fixture modification was performed.
- Verification was confined to ordinary files under the resolved sanitized fixture root; paths containing reparse points were rejected. The fixture uses normalized capsule/header names such as capsule_zh.jpg, not asserted raw Steam PICS paths.

## Requested source status

- 70300: capsule.jpg 300x450, header.jpg 460x215, hero.jpg 1920x620, logo.png 640x360. The measured header source is 460x215, not a 920x430 2x source.
- 4842880: no declared artwork rows and no staged AppID directory.
- Named 2x artwork rows across this manifest: 0.
- A 1x header is not proof of a 2x header; another AppID or a resized/cropped Hero is not a substitute for missing portrait art. Missing sources remain missing.
- No live userdata account/grid, raw Steam cache or credentials were inspected. Same-owner grid lookup and 40-hex cache layouts have synthetic Rust unit-test cases (not executed in this no-Cargo lane), not claimed as observed staging files.

## Independently verified source hashes

| Staged path (relative to fixture root) | Published and independently matched SHA-256 | Image-header pixels (W x H) |
|---|---|---|
| assets/librarycache/70300/capsule.jpg | 4540b670a82e9a61643702644642826c3224831c49fb461db6e24195bee91276 | 300x450 |
| assets/librarycache/70300/header.jpg | 89dd5fdcbeb13d0773e3c83a4cf2b41f45d83981e233c88865fc73d6186480fe | 460x215 |
| assets/librarycache/70300/hero.jpg | 399ad01796b4ef0ba8ace7ccbf88265857f0330ea2c7cc87ca7f86a1445f6664 | 1920x620 |
| assets/librarycache/70300/logo.png | da7a686b6c8e0d260093f1fa592db61df09d4c7d426e94fdcc9fc32d91442706 | 640x360 |
| assets/librarycache/3447040/capsule_zh.jpg | 64dc05f868a1adc416aaf960764af327fc6c94f4a1cef785fb85a3df1050e195 | 300x450 |
| assets/librarycache/3447040/header_zh.jpg | 7172f0e0c3a63c4127f1100d02c6164293536eae0638f3cd00337aafa9741c5a | 460x215 |
| assets/librarycache/1799840/capsule_zh.jpg | 37d63247e81b82b0e559f7fbd3111f39d2dfd221d2fdff9997c18749d0f4e27a | 300x450 |
| assets/librarycache/1799840/header_zh.jpg | 6ea75ba67118f072092095dc3c3e8cb7959db2d75f24dd4fab2931fe5278533a | 460x215 |
| assets/librarycache/2058180/capsule_zh.jpg | fc2d03a600efa5a392e8b9d9bd7f35ea4c0c722e6e5131ee27de189bd849bff9 | 300x450 |
| assets/librarycache/2058180/header_zh.jpg | 619a0409820694db55da2115631af63d64248df8a62454ba376bcb04d0515776 | 460x215 |
| assets/librarycache/960990/header_zh.jpg | 9a20bd03ed58a0e869c6c402997438ad283891f4676e75061488bd9e43c324dc | 460x215 |
| assets/librarycache/752470/header_zh.jpg | 6cf512f4e16121d6e99e67b827dfb5927db6489c4ec73c7736695125d21495b2 | 460x215 |
| assets/librarycache/1876890/capsule_zh.jpg | 5caf682342bf10d90f5ba06d0a06a4b686998b1aede598cc0fa6a9f8f366b3c4 | 300x450 |
| assets/librarycache/1876890/header_zh.jpg | 928bf888e515e184a6f5c9f7ca9b4d98815fe04104d625c00dca2531712872cb | 460x215 |
| assets/librarycache/2755480/capsule_zh.jpg | e16ef4ed599d6f1df1a2a737a316a4c1dfb13bd6557623c74ab394da9d1b2a3a | 300x450 |
| assets/librarycache/2755480/header_zh.jpg | 97a58fb43edadecf341c1627c34b88910dd6f1c92b4e537343445056e94233ac | 460x215 |
| assets/librarycache/843810/capsule_zh.jpg | df7a7e835e8a05877671e249278a49ae2cf7c6204847ce580651f3f205cceeac | 300x450 |
| assets/librarycache/843810/header_zh.jpg | fb365e45f03a810c2d2789394a8fa3ccb3809251a5d327f374eed3147b2e5009 | 460x215 |
| assets/librarycache/2781750/capsule_zh.jpg | a9d82b8a353cf6ddef6b172348be9154469554105ee5c38530c4384e7f9d7205 | 300x450 |
| assets/librarycache/2781750/header_zh.jpg | ea6dd4a170947af6e4851ac503fead957c131fa23b5e3a914cf0257cbb9aaa01 | 460x215 |
| assets/librarycache/2419670/capsule_zh.jpg | 242ebf64aac7e8e0b984ce59a05b39655853ccd4279268e8eebce127e457248a | 300x450 |
| assets/librarycache/2419670/header_zh.jpg | 344b4a7632361d281a691db199f35b8a7544a6ed51ba3ad0802ac2084ac597d3 | 460x215 |
| assets/librarycache/942970/capsule_zh.jpg | a0b1457b78df658fd71df08c79458a5b7e19c2ecb162fb35a2099e476562ba7a | 300x450 |
| assets/librarycache/942970/header_zh.jpg | e246a45e786085ea2568660f375c9b35ca524f0c349860f113c14a1d9953250f | 460x215 |
| assets/librarycache/3528450/capsule_zh.jpg | 556d83ac31d24d8bd203d1782e398af7e58b044d9891973b29d01d5f036a3ccc | 300x450 |
| assets/librarycache/3528450/header_zh.jpg | 7086667f09a635a593bd7bca165804194b7d631d0665fccacc5f93357682635e | 460x215 |
| assets/librarycache/3156330/capsule_zh.jpg | ded90f86585764227d2814c2e7b5407e81c6d13c1598f53ddaae934d4ea6b9de | 300x450 |
| assets/librarycache/3156330/header_zh.jpg | 0335c9133e692ef016c05dade4b8c1f3ae51e7df95fc7ed6340c573cd7305215 | 460x215 |
| assets/librarycache/1104660/header_zh.jpg | 7df64cef1ac3337f2ab5663f92d250f9ff132a39375c99e52cb31fac6c5e2f0b | 460x215 |
| assets/librarycache/2697560/capsule_zh.jpg | 7c52b367df23cf57818995e536a536e784a5fe0b5e3ea4b984cd22bcc2e31b8d | 300x450 |
| assets/librarycache/2697560/header_zh.jpg | 690d31c4fb5954cbb827105fc67e16dddf301e7c8f97bd9655d661d0a349c7ea | 460x215 |
| assets/librarycache/1746030/capsule_zh.jpg | f4c787a97b34ce5c94413387a4aae4bf12947cbe1b74e131f3bd869c2f379491 | 300x450 |
| assets/librarycache/1746030/header_zh.jpg | 227a7fdadd937f2751320c3ddc6571082b49c03eaa04510fedf54881a19349a3 | 460x215 |
| assets/librarycache/2962480/capsule_zh.jpg | 3bf78b72ab5561af17b50fa2766e0b6ccdbb46c0e78382865678a2f9e81befb1 | 300x450 |
| assets/librarycache/2962480/header_zh.jpg | 74ef2dcca8701a704950d86dc503fd28b4219e00014e7e072659d16741443577 | 460x215 |
| assets/librarycache/1718570/capsule_zh.jpg | d68bdb1c0a11d89bfe21bf4c892d5b63099eaaeed55dbcb9c7d81e4fb477cfc3 | 300x450 |
| assets/librarycache/1718570/header_zh.jpg | a9c2817ca9ae619905af3d60bcbc14eac9daa87d5b856558a7fcd71ce4cdc4d5 | 460x215 |
| assets/librarycache/1299360/capsule_zh.jpg | b549319fa89f40d3b0844125c7252f8cb9807822827200ac5c00c3888cffb689 | 300x450 |
| assets/librarycache/1299360/header_zh.jpg | 32e4b866f7185ad0c41cf0362861cc124a6bb78f76f909435146502ef19e610a | 460x215 |
| assets/librarycache/1683950/capsule_zh.jpg | 755692890baceb4bc320eff095b293cbd940e806fea4f00fadf380bdbc08de9a | 300x450 |
| assets/librarycache/1683950/header_zh.jpg | 20fc8b11741619de4b2f85743fc861e555e7954d9ca726d48f3d30943093f304 | 460x215 |
| assets/librarycache/1931770/capsule_zh.jpg | 5100d5ca3daae0f982573be423a5285e5332663c71afe2f742c5fc17bfce1222 | 300x450 |
| assets/librarycache/1931770/header_zh.jpg | e41c4a8a888f1225146d4193b7e79cdffd515921c34169863c1274327363fddb | 460x215 |
| assets/librarycache/1467920/capsule_zh.jpg | 547236a3e50db802c88a233c92eca59873ffa916c0cf424ad7547f93a4ebc3dd | 300x450 |
| assets/librarycache/1467920/header_zh.jpg | 137b5862fba34b650e13792d8d73555a9ce5a04e16885b66a5d2e68284605248 | 460x215 |
| assets/librarycache/977880/capsule_zh.jpg | fd275bac63d1cbaea59f143c9a88bf537a2452d0dba13544b331920f3bdf88e2 | 300x450 |
| assets/librarycache/3611760/capsule_zh.jpg | 8c794edd5469f11c695d9571af9e470bf82790d2cc235000fdc15bd1c1aa6809 | 300x450 |
| assets/librarycache/3611760/header_zh.jpg | 977fc90ef22a0b7f4b17ece10db731bb335948263b2506c2c99372370b0b5a53 | 460x215 |
| assets/librarycache/4017880/capsule_zh.jpg | 0c2520a58f0d970b391ff15052d815512a0aac33d8201fbc9d6c62639fe6bce7 | 300x450 |
| assets/librarycache/4017880/header_zh.jpg | 2b28097758aa7512ccc5228660071f7e5e2d8717ac140ab270f11dfdc2d62462 | 460x215 |
| assets/librarycache/3219580/capsule_zh.jpg | b69500d267d97d8b7d27ec1f369ba3f88d2361f75baefa75045a37fbd17c7756 | 300x450 |
| assets/librarycache/3219580/header_zh.jpg | adfe22e68b463e341c2abf1b84acfee3aeadd8db2f2f4a319d023a67ab387338 | 460x215 |
| assets/librarycache/2333000/capsule_zh.jpg | 3c01814b6b5c62f8fef96b3cc942661d770442e60d5a96e4ea919a4f42a364b0 | 300x450 |
| assets/librarycache/2333000/header_zh.jpg | 30907b0794ac3f446b0708fd339047639d63d0c8152557a598a97708bd2ec27f | 460x215 |
| assets/librarycache/2124120/header_zh.jpg | 0e17e6b89f16d90e0eba0d64aae24990f55693c5717ddf80c250f3bb9db072a8 | 460x215 |
| assets/librarycache/3404260/capsule_zh.jpg | cac3463a3fa8b6f4f265ee6846a5e10a9bee14d36f1e76dd9f24391638643203 | 300x450 |
| assets/librarycache/3404260/header_zh.jpg | af6b7c6544f6b827cef84ce1f19ceae6b81473d5cdd36ffda14e72d753b83108 | 460x215 |
| assets/librarycache/949480/capsule_zh.jpg | 9a40b312b614be3e76273306be3f5f513370ad3d25a30a816d4f211704c06383 | 300x450 |

## W52AG regression check

Read-only assertions PASS: manifest digest unchanged, 536 rows, 58 unique selected files, all selected byte hashes match, all selected image headers readable, localized cards have the expected orientation, 70300 header is 460x215, no named 2x records, no 4842880 records/directory. This verifies the staging evidence, not the runtime renderer or pixel parity.
The existing resolver and its four previous-wave regression cases were retained unchanged; no new genuine source or further resolver defect was demonstrated by this verification.
