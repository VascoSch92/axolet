# Changelog

## 0.1.0 (2026-12-31)


### ⚠ BREAKING CHANGES

* **harness:** bind answers to the displayed Asking event ([#242](https://github.com/VascoSch92/axolet/issues/242))
* **train:** reject incomplete token accounting under cost caps ([#244](https://github.com/VascoSch92/axolet/issues/244))

### Features

* **gateway:** restrict tool effects to a private workspace ([#245](https://github.com/VascoSch92/axolet/issues/245)) ([5dc3b61](https://github.com/VascoSch92/axolet/commit/5dc3b612f99934ebf44209d7870ca00146fb33c5))
* give the settings a card, and put the archive in the data ([ea81854](https://github.com/VascoSch92/axolet/commit/ea818548e55cb305f4579263018d49002a3b44f0))
* give the settings a card, and put the archive in the data ([de508ee](https://github.com/VascoSch92/axolet/commit/de508ee838e7e51537ac0f18b586568e64791bab))
* leave with Escape from the first page ([#205](https://github.com/VascoSch92/axolet/issues/205)) ([9ec5f8b](https://github.com/VascoSch92/axolet/commit/9ec5f8b469d7072119155e8cdd75dbd3cf553754))
* let a separate program provide the environment ([#206](https://github.com/VascoSch92/axolet/issues/206)) ([91a9a0e](https://github.com/VascoSch92/axolet/commit/91a9a0eddb0c60dd51223a99c0f5650413da83fd))
* make taps and swipes work on the screen ([#215](https://github.com/VascoSch92/axolet/issues/215)) ([8b94db0](https://github.com/VascoSch92/axolet/commit/8b94db051d00637d4d2e97b418f79cb7a7b19ad6))
* open the docs from the screen ([#204](https://github.com/VascoSch92/axolet/issues/204)) ([fe0e6b8](https://github.com/VascoSch92/axolet/commit/fe0e6b85c52f2b922270e5b340030a6620e92248))
* open tool calls one by one ([#217](https://github.com/VascoSch92/axolet/issues/217)) ([cee0cd8](https://github.com/VascoSch92/axolet/commit/cee0cd82a4ed6a05f19765ef142c05bda6dbc24b))
* show the plugins as one list on a narrow screen ([#214](https://github.com/VascoSch92/axolet/issues/214)) ([aa7ef11](https://github.com/VascoSch92/axolet/commit/aa7ef11e4e4a9190ff6783df28b314f84a07170a))
* show your conversations on a narrow first page ([#212](https://github.com/VascoSch92/axolet/issues/212)) ([f73298a](https://github.com/VascoSch92/axolet/commit/f73298abff74b7d3120da7520707f4f5aa1bcdbe))
* show your stats in the settings ([c76c3a3](https://github.com/VascoSch92/axolet/commit/c76c3a3d0cb38276ec2a99935c791b43541fd0de))
* show your stats in the settings ([f53aaf7](https://github.com/VascoSch92/axolet/commit/f53aaf769f68b35e4821b7e213ae8f4c7f3eeb6b))


### Bug Fixes

* **agent-loop:** pin version and policy before the first step ([#247](https://github.com/VascoSch92/axolet/issues/247)) ([1aced7d](https://github.com/VascoSch92/axolet/commit/1aced7da39a14387156f095e9174504a6647ec5c))
* **agent-loop:** recover a missing terminal conversation state ([#240](https://github.com/VascoSch92/axolet/issues/240)) ([49fd406](https://github.com/VascoSch92/axolet/commit/49fd40699dcb7deb1045700902595883565c109c)), refs [#223](https://github.com/VascoSch92/axolet/issues/223)
* ask before a bump replaces a plugin that you edited ([#207](https://github.com/VascoSch92/axolet/issues/207)) ([359e354](https://github.com/VascoSch92/axolet/commit/359e354925d70057a823066c5846106f15589318))
* **context:** identify model requests by call ID instead of tool name ([#251](https://github.com/VascoSch92/axolet/issues/251)) ([1e75b8c](https://github.com/VascoSch92/axolet/commit/1e75b8c3e7d9a2bd94c770907e378c6974a9f29e))
* **context:** withhold replacement versions from clipped file reads ([#239](https://github.com/VascoSch92/axolet/issues/239)) ([ae737bb](https://github.com/VascoSch92/axolet/commit/ae737bb23a8eb7b908f8e96715a82c16a3e242f7)), refs [#219](https://github.com/VascoSch92/axolet/issues/219)
* **event-log:** restore the first durable head before appending again ([#235](https://github.com/VascoSch92/axolet/issues/235)) ([07625b0](https://github.com/VascoSch92/axolet/commit/07625b086fdbec8495df52199533ae7ac126816e)), refs [#221](https://github.com/VascoSch92/axolet/issues/221)
* **event-log:** serialize conversation deletes through log removal ([#234](https://github.com/VascoSch92/axolet/issues/234)) ([d5998d8](https://github.com/VascoSch92/axolet/commit/d5998d8d5bbfe9bfd36c2c4bfaa8c22ad603280c)), refs [#220](https://github.com/VascoSch92/axolet/issues/220)
* **event-log:** wake subscriptions following independent writers ([#241](https://github.com/VascoSch92/axolet/issues/241)) ([6b746c2](https://github.com/VascoSch92/axolet/commit/6b746c20954dafcb2a8b2a8522cb3429904be61c)), refs [#224](https://github.com/VascoSch92/axolet/issues/224)
* **gateway:** bind Unix file operations to open directories and file handles ([#246](https://github.com/VascoSch92/axolet/issues/246)) ([a4316c3](https://github.com/VascoSch92/axolet/commit/a4316c3f892a48c4c03d4c26bb4ea20af7e9e3ea))
* **gateway:** clean up only temporary files owned by the replacement ([#238](https://github.com/VascoSch92/axolet/issues/238)) ([d45f5a8](https://github.com/VascoSch92/axolet/commit/d45f5a89e17a5a14b4116ee99e54fdfb93941acb)), refs [#225](https://github.com/VascoSch92/axolet/issues/225)
* **harness:** bind answers to the displayed Asking event ([#242](https://github.com/VascoSch92/axolet/issues/242)) ([4fc1bc3](https://github.com/VascoSch92/axolet/commit/4fc1bc3aa80a4c0481faf84f6a9bf5a702439ea8)), refs [#227](https://github.com/VascoSch92/axolet/issues/227)
* keep the keys in the last row whole on a narrow screen ([#213](https://github.com/VascoSch92/axolet/issues/213)) ([85733f4](https://github.com/VascoSch92/axolet/commit/85733f47ebacff911527b6d6530e73ce39e607ee))
* **model-http:** reject replies cut off by the output limit ([#237](https://github.com/VascoSch92/axolet/issues/237)) ([a6855b7](https://github.com/VascoSch92/axolet/commit/a6855b79168a7cccf6eee14c0fc7852d74023a37)), refs [#222](https://github.com/VascoSch92/axolet/issues/222)
* **train:** reject incomplete token accounting under cost caps ([#244](https://github.com/VascoSch92/axolet/issues/244)) ([732b797](https://github.com/VascoSch92/axolet/commit/732b797df21ce1bdc324b63b2c2c49e4b85b37a0)), refs [#228](https://github.com/VascoSch92/axolet/issues/228)
* **versions:** lock the approved tip through promotion cleanup ([#236](https://github.com/VascoSch92/axolet/issues/236)) ([4f9f478](https://github.com/VascoSch92/axolet/commit/4f9f478ee3b2daf8d14ad4bb67280e0c0d1fca6b)), refs [#218](https://github.com/VascoSch92/axolet/issues/218)


### Performance Improvements

* **context:** resume trimming at the oldest eligible block ([#249](https://github.com/VascoSch92/axolet/issues/249)) ([20d2293](https://github.com/VascoSch92/axolet/commit/20d2293bf87d3e034782188d0be17f1ef19901cd))
* **tool-fs:** avoid allocating a slice for every line ([#248](https://github.com/VascoSch92/axolet/issues/248)) ([6c4aa64](https://github.com/VascoSch92/axolet/commit/6c4aa6407cb8962891a11306316956e87d492f84))
* **tool-fs:** bound partial reads at the gateway ([#254](https://github.com/VascoSch92/axolet/issues/254)) ([1b9389f](https://github.com/VascoSch92/axolet/commit/1b9389f8e4d993b8670d2f9522e222f636a56ebf))
* **train:** read selected artifact files in a single batch ([#252](https://github.com/VascoSch92/axolet/issues/252)) ([1bdb522](https://github.com/VascoSch92/axolet/commit/1bdb52251e629ecbabf0494af19ccb3401892806))
