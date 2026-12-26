package jp.htsign.clipferry

import android.annotation.SuppressLint
import android.content.Intent
import android.graphics.BitmapFactory
import android.os.PowerManager
import android.provider.Settings.ACTION_ACCESSIBILITY_SETTINGS
import android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS
import android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.Image
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.PrimaryTabRow
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Tab
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.net.toUri
import java.io.File
import java.io.IOException
import jp.htsign.clipferry.protocol.Clip
import jp.htsign.clipferry.protocol.HISTORY_MAX
import jp.htsign.clipferry.protocol.Kind
import jp.htsign.clipferry.protocol.Pairing
import jp.htsign.clipferry.protocol.RelayState
import jp.htsign.clipferry.protocol.State
import jp.htsign.clipferry.protocol.randomBytes
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
fun MainScreen(app: App, incoming: String?, resumed: Int, onIncomingDone: () -> Unit) {
    val state by app.engine.state.collectAsState()
    val secret by app.secret.collectAsState()
    var tab by rememberSaveable { mutableIntStateOf(if (secret == null) 1 else 0) }
    var joining by remember { mutableStateOf<Pairing?>(null) }
    var joinError by remember { mutableStateOf<String?>(null) }

    fun tryLink(link: String) {
        try {
            joining = Pairing.fromLink(link)
            joinError = null
        } catch (e: IllegalArgumentException) {
            joinError = e.message
        }
    }
    if (incoming != null) {
        tab = 1
        tryLink(incoming)
        onIncomingDone()
    }

    Scaffold(
        topBar = {
            Column(Modifier.background(MaterialTheme.colorScheme.surface)) {
                Spacer(Modifier.statusBarsPadding())
                Row(Modifier.padding(horizontal = 16.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("clipferry", style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
                    val n = state.peers.size
                    Text(
                        if (secret == null) "未設定" else if (n == 0) "接続なし" else "$n 台と接続中",
                        style = MaterialTheme.typography.labelLarge,
                        color = if (n > 0) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                PrimaryTabRow(tab) {
                    listOf("履歴", "端末", "設定").forEachIndexed { i, t -> Tab(tab == i, { tab = i }, text = { Text(t) }) }
                }
            }
        },
        floatingActionButton = {
            if (tab == 0 && secret != null) {
                val c = LocalContext.current
                ExtendedFloatingActionButton(
                    onClick = { c.startActivity(SendActivity.intent(c)) },
                    icon = { Icon(painterResource(R.drawable.ic_ferry), null) },
                    text = { Text("クリップボードを送る") },
                )
            }
        },
    ) { pad ->
        when (tab) {
            0 -> HistoryTab(app, state, pad)
            1 -> DevicesTab(app, state, secret, joinError, pad, ::tryLink)
            else -> SettingsTab(app, state, resumed, pad)
        }
    }

    joining?.let { p ->
        AlertDialog(
            onDismissRequest = { joining = null },
            title = { Text("この端末グループに参加しますか？") },
            text = {
                Text(
                    "これからコピーする内容が、このグループの端末と共有されます。自分の端末で表示したリンクか QR コードのときだけ参加してください。" +
                        if (secret != null) "\n\nいまのグループからは抜けます。" else "",
                )
            },
            confirmButton = {
                TextButton({
                    val s = app.settings.value
                    app.update(
                        settings = if (p.relayUrl.isEmpty()) s else s.copy(relayEnabled = true, relayUrl = p.relayUrl),
                        secret = p.secret,
                        relayKey = p.relayKey.ifEmpty { app.relayKey.value },
                    )
                    joining = null
                }) { Text("参加する") }
            },
            dismissButton = { TextButton({ joining = null }) { Text("やめる") } },
        )
    }
}

// ---- 履歴 ----

@Composable
private fun HistoryTab(app: App, state: State, pad: PaddingValues) {
    var query by rememberSaveable { mutableStateOf("") }
    var confirm by remember { mutableStateOf(false) }
    val q = query.trim().lowercase()
    val list = state.entries.filter { q.isEmpty() || matches(it, q) }
    LazyColumn(
        Modifier.fillMaxSize().padding(pad).imePadding(),
        contentPadding = PaddingValues(12.dp, 12.dp, 12.dp, 96.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(query, { query = it }, Modifier.weight(1f), placeholder = { Text("検索") }, singleLine = true)
                TextButton({ confirm = true }, enabled = state.entries.isNotEmpty()) { Text("消去…") }
            }
        }
        items(state.transfers, key = { "t${it.id}${it.via}" }) { t ->
            Column(Modifier.padding(horizontal = 4.dp)) {
                Text(
                    "${if (t.sending) "送信中" else "受信中"}: ${t.label}（${size(t.done)} / ${size(t.total)}）",
                    style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                LinearProgressIndicator({ if (t.total == 0L) 1f else t.done.toFloat() / t.total }, Modifier.fillMaxWidth().padding(top = 4.dp))
            }
        }
        items(list, key = { it.id }) { ClipRow(app, it) }
        if (list.isEmpty()) {
            item {
                Column(Modifier.fillMaxWidth().padding(top = 64.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(if (state.entries.isEmpty()) "まだ何もありません" else "見つかりません")
                    if (state.entries.isEmpty()) Hint("他の端末でコピーすると、ここに並びます")
                }
            }
        }
    }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("履歴をすべて消しますか？") },
            text = { Text("この端末の履歴だけを消します。他の端末には影響しません。") },
            confirmButton = {
                TextButton({
                    app.scope.launch { app.engine.clear() }
                    confirm = false
                }) { Text("すべて消す", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton({ confirm = false }) { Text("やめる") } },
        )
    }
}

@Composable
private fun ClipRow(app: App, clip: Clip) {
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    val h = clip.header
    Card(
        colors = CardDefaults.cardColors(MaterialTheme.colorScheme.surfaceContainer),
        modifier = Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).clickable(onClickLabel = "コピーする") {
            app.scope.launch {
                app.engine.reuse(clip.id)?.let { withContext(Dispatchers.Main) { app.board.write(it) } }
            }
            app.toast("コピーしました")
        },
    ) {
        Row(Modifier.padding(start = 14.dp, top = 10.dp, bottom = 10.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            if (h.kind == Kind.IMAGE) {
                val img by produceState<ImageBitmap?>(null, clip.id) {
                    value = withContext(Dispatchers.IO) { clip.files.firstOrNull()?.let { thumbnail(it, 256) } }
                }
                Box(Modifier.size(72.dp, 56.dp), contentAlignment = Alignment.Center) {
                    img?.let { Image(it, null, Modifier.fillMaxSize()) }
                }
                Spacer(Modifier.width(12.dp))
            }
            Column(Modifier.weight(1f)) {
                val title = when (h.kind) {
                    Kind.TEXT -> clip.text.orEmpty().take(300).split(Regex("\\s+")).joinToString(" ").trim()
                    Kind.IMAGE -> "画像"
                    Kind.FILES -> h.items.take(5).joinToString("、") { it.name }
                }
                Text(title, maxLines = 2, overflow = TextOverflow.Ellipsis)
                val detail = when (h.kind) {
                    Kind.TEXT -> "${clip.text.orEmpty().length} 文字"
                    Kind.IMAGE -> size(h.size)
                    Kind.FILES -> if (h.items.size > 1) "${h.items.size} 個 ${size(h.size)}" else size(h.size)
                }
                Hint("${h.originName} ・ ${ago(h.ts)} ・ $detail")
            }
            Box {
                TextButton({ menu = true }, Modifier.semantics { contentDescription = "その他の操作" }) { Text("⋮") }
                DropdownMenu(menu, { menu = false }) {
                    DropdownMenuItem({ Text("共有") }, {
                        menu = false
                        context.startActivity(app.board.shareIntent(clip))
                    })
                    if (clip.files.isNotEmpty()) {
                        DropdownMenuItem({ Text("ダウンロードに保存") }, {
                            menu = false
                            app.scope.launch {
                                app.toast(
                                    try {
                                        "${app.board.saveToDownloads(clip)} 個を「ダウンロード/clipferry」に保存しました"
                                    } catch (e: IOException) {
                                        "保存できませんでした: ${e.message}"
                                    },
                                )
                            }
                        })
                    }
                    DropdownMenuItem({ Text("消す", color = MaterialTheme.colorScheme.error) }, {
                        menu = false
                        app.scope.launch { app.engine.remove(clip.id) }
                    })
                }
            }
        }
    }
}

// ---- 端末 ----

@Composable
private fun DevicesTab(
    app: App, state: State, secret: ByteArray?, joinError: String?, pad: PaddingValues, onLink: (String) -> Unit,
) {
    val context = LocalContext.current
    val scan = rememberLauncherForActivityResult(ScanQr) { it?.let(onLink) }
    var link by rememberSaveable { mutableStateOf("") }
    var reset by remember { mutableStateOf(false) }
    Page(pad) {
        if (secret != null) {
            Section("繋がっている端末") {
                if (state.peers.isEmpty()) {
                    Text("まだどの端末とも繋がっていません")
                    Hint("同じネットワークの PC は自動で見つかります。30 秒ほどかかることがあります")
                }
                for (p in state.peers) {
                    val way = p.lan?.let { "LAN（${it.substringBeforeLast(':')}）" } ?: "WAN"
                    val os = when (p.platform) {
                        "windows" -> "Windows"
                        "android" -> "Android"
                        else -> p.platform
                    }
                    Text(p.name, fontWeight = FontWeight.Medium)
                    Hint(listOf(os, way).filter { it.isNotEmpty() }.joinToString(" ・ "))
                }
            }
        }
        Section(if (secret == null) "PC と繋ぐ" else "別のグループに移る") {
            Text("PC の clipferry で「端末」を開き、QR コードかリンクを表示してください。")
            Button({ scan.launch(Unit) }) { Text("QR コードを読み取る") }
            OutlinedTextField(
                link, { link = it }, Modifier.fillMaxWidth(), label = { Text("ペアリングリンク") },
                placeholder = { Text("clipferry://pair?…") }, singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false),
            )
            OutlinedButton({ onLink(link) }, enabled = link.isNotBlank()) { Text("リンクで参加") }
            joinError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        }
        if (secret == null) {
            Section("最初の端末として使う") {
                Text("この端末でペアリングキーを作ります。")
                OutlinedButton({ app.update(secret = randomBytes(32)) }) { Text("キーを作る") }
            }
        } else {
            Section("端末を追加") {
                Text("追加したい端末に、このリンクを渡します。")
                OutlinedButton({
                    val s = app.settings.value
                    val p = if (s.relayEnabled) Pairing(secret, s.relayUrl, app.relayKey.value) else Pairing(secret)
                    app.board.writeSecret(p.toLink())
                    app.toast("コピーしました")
                }) { Text("リンクをコピー") }
                Hint("リンクには鍵が入っています。自分の端末以外には渡さないでください")
                TextButton({ reset = true }) { Text("ペアリングキーを作り直す…", color = MaterialTheme.colorScheme.error) }
            }
        }
    }
    if (reset) {
        AlertDialog(
            onDismissRequest = { reset = false },
            title = { Text("キーを作り直しますか？") },
            text = { Text("いまの端末とは繋がらなくなります。端末をなくしたときに使います。") },
            confirmButton = {
                TextButton({
                    app.update(secret = randomBytes(32))
                    reset = false
                }) { Text("作り直す", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton({ reset = false }) { Text("やめる") } },
        )
    }
}

// ---- 設定 ----

@SuppressLint("BatteryLife")
@Composable
private fun SettingsTab(app: App, state: State, resumed: Int, pad: PaddingValues) {
    val context = LocalContext.current
    val s by app.settings.collectAsState()
    val prefs by app.prefs.collectAsState()
    val relayKey by app.relayKey.collectAsState()
    val focus = LocalFocusManager.current
    var showLicenses by rememberSaveable { mutableStateOf(false) }
    // ライセンスの画面から戻ったときに、元の位置を出す
    val scroll = rememberScrollState()
    if (showLicenses) {
        LicensesPage(pad) { showLicenses = false }
        return
    }
    Page(pad, scroll) {
        Section("自動送信") {
            val on = remember(resumed, state) { CopyWatcher.running }
            Text(if (on) "コピーを検知して自動で送ります" else "ユーザー補助で「clipferry 自動送信」を有効にすると、コピーしただけで送れます")
            if (on) {
                Toggle("コピーしたら自動で送る", prefs.autoSend) { app.update(prefs.copy(autoSend = it)) }
            } else {
                Button({ context.startActivity(Intent(ACTION_ACCESSIBILITY_SETTINGS)) }) { Text("ユーザー補助の設定を開く") }
                Hint("「制限付き設定」と表示されて有効にできないときは、アプリ情報の右上のメニューから「制限付き設定を許可」を選んでください")
                TextButton({
                    context.startActivity(Intent(ACTION_APPLICATION_DETAILS_SETTINGS, "package:${context.packageName}".toUri()))
                }) { Text("アプリ情報を開く") }
            }
            Hint("検知できないアプリもあります。そのときは、通知の「クリップボードを送る」、クイック設定のタイル、共有メニューを使ってください")
        }
        val exempt = remember(resumed) {
            context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)
        }
        if (!exempt) {
            Section("電池の最適化") {
                Text("対象から外すと、画面を消している間も受信できます。")
                OutlinedButton({
                    context.startActivity(Intent(ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, "package:${context.packageName}".toUri()))
                }) { Text("対象から外す") }
            }
        }
        Section("履歴") {
            var n by remember(s.historyLimit) { mutableIntStateOf(s.historyLimit) }
            Text("保持する件数: $n")
            Slider(
                n.toFloat(), { n = it.roundToInt() }, valueRange = 1f..HISTORY_MAX.toFloat(),
                onValueChangeFinished = { app.update(s.copy(historyLimit = n)) },
                modifier = Modifier.semantics { contentDescription = "保持する件数" },
            )
            Choice("メモリにだけ保持する", "アプリが終了すると消えます。画像とファイルは、貼り付けに使うため一時的にアプリ内へ置きます", !s.historyPersist) {
                app.update(s.copy(historyPersist = false))
            }
            Choice("ディスクにも記録する", "再起動しても復元します。テキストは暗号化して保存します", s.historyPersist) {
                app.update(s.copy(historyPersist = true))
            }
        }
        Section("共有") {
            Toggle("この端末から送る", s.send) { app.update(s.copy(send = it)) }
            Toggle("他の端末から受け取る", s.receive) { app.update(s.copy(receive = it)) }
            Toggle("テキスト", s.shareText) { app.update(s.copy(shareText = it)) }
            Toggle("画像", s.shareImages) { app.update(s.copy(shareImages = it)) }
            Toggle("ファイル", s.shareFiles) { app.update(s.copy(shareFiles = it)) }
            Field("1 回の上限（MB）", s.maxMb.toString(), number = true) { v -> v.toIntOrNull()?.let { app.update(s.copy(maxMb = it)) } }
            Field("WAN での上限（MB）", s.relayMaxMb.toString(), number = true) { v -> v.toIntOrNull()?.let { app.update(s.copy(relayMaxMb = it)) } }
            Toggle("受信したら通知を出す", prefs.notifyReceived) { app.update(prefs.copy(notifyReceived = it)) }
        }
        Section("LAN") {
            Toggle("同じネットワークの PC と直接繋ぐ", s.lanEnabled) { app.update(s.copy(lanEnabled = it)) }
            Field("ポート（全端末で同じ値）", s.lanPort.toString(), number = true) { v -> v.toIntOrNull()?.let { app.update(s.copy(lanPort = it)) } }
            Field("自動で見つからない PC（1 行に 1 つ）", s.lanPeers.joinToString("\n"), lines = 2) { app.update(s.copy(lanPeers = it.lines())) }
        }
        Section("WAN（Cloudflare Workers）") {
            Toggle("中継を使って外からも繋ぐ", s.relayEnabled) { app.update(s.copy(relayEnabled = it)) }
            when (val r = state.relay) {
                RelayState.Off -> {}
                RelayState.Connecting -> Hint("接続しています…")
                RelayState.Connected -> Text("接続中", color = MaterialTheme.colorScheme.primary)
                is RelayState.Error -> Text(r.message, color = MaterialTheme.colorScheme.error)
            }
            Field("中継の URL", s.relayUrl) { app.update(s.copy(relayUrl = it.trim())) }
            Field("アクセスキー", relayKey, secret = true) { app.update(relayKey = it.trim()) }
            Toggle("相手が切断中なら、中継に預けて後で届ける", s.relayDeposit) { app.update(s.copy(relayDeposit = it)) }
            Hint("内容は端末側で暗号化するので、中継では読めません。URL とキーは PC のリンクから自動で入ります")
        }
        Section("この端末") {
            Field("端末の名前", s.deviceName) { app.update(s.copy(deviceName = it)) }
        }
        if (state.log.isNotEmpty()) {
            Section("記録") { state.log.takeLast(20).reversed().forEach { (t, m) -> Hint("${ago(t)}: $m") } }
        }
        Hint("clipferry ${BuildConfig.VERSION_NAME}")
        OutlinedButton({
            // 入力の途中の欄を反映してから、画面を移る
            focus.clearFocus()
            showLicenses = true
        }) { Text("ライセンス情報を表示") }
    }
}

// ---- ライセンス ----

@Composable
private fun LicensesPage(pad: PaddingValues, onBack: () -> Unit) {
    val resources = LocalResources.current
    val licenses by produceState(emptyList<License>(), resources) {
        value = withContext(Dispatchers.IO) {
            parseLicenses(resources.openRawResource(R.raw.aboutlibraries).bufferedReader().use { it.readText() })
        }
    }
    BackHandler(onBack = onBack)
    LazyColumn(
        Modifier.fillMaxSize().padding(pad),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item { OutlinedButton(onBack) { Text("戻る") } }
        item { Text("ライセンス情報", style = MaterialTheme.typography.titleLarge) }
        items(licenses, key = { it.name }) { LicenseCard(it) }
    }
}

@Composable
private fun LicenseCard(license: License) {
    var open by rememberSaveable { mutableStateOf(false) }
    Card(colors = CardDefaults.cardColors(MaterialTheme.colorScheme.surfaceContainer), modifier = Modifier.fillMaxWidth()) {
        Text(
            "${if (open) "▾" else "▸"} ${license.name}",
            Modifier.fillMaxWidth().clickable(onClickLabel = if (open) "閉じる" else "開く") { open = !open }.padding(16.dp),
            style = MaterialTheme.typography.titleMedium,
        )
        if (open) {
            Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                for (text in license.texts) {
                    Text(text.libraries, fontWeight = FontWeight.Medium)
                    Hint(text.body)
                }
            }
        }
    }
}

// ---- 部品 ----

@Composable
private fun Page(
    pad: PaddingValues, scroll: ScrollState = rememberScrollState(), content: @Composable ColumnScope.() -> Unit,
) = Column(
    Modifier.fillMaxSize().padding(pad).imePadding().verticalScroll(scroll).padding(16.dp),
    verticalArrangement = Arrangement.spacedBy(16.dp), content = content,
)

@Composable
private fun Section(title: String, content: @Composable ColumnScope.() -> Unit) = Column {
    Text(title, style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(start = 4.dp, bottom = 6.dp))
    Card(colors = CardDefaults.cardColors(MaterialTheme.colorScheme.surfaceContainer), modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
    }
}

@Composable
private fun Hint(text: String) =
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Toggle(label: String, on: Boolean, change: (Boolean) -> Unit) = Row(
    Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.Switch) { change(!on) },
    verticalAlignment = Alignment.CenterVertically,
) {
    Text(label, Modifier.weight(1f).padding(end = 12.dp))
    Switch(on, null)
}

@Composable
private fun Choice(label: String, hint: String, on: Boolean, pick: () -> Unit) = Row(
    Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.RadioButton, onClick = pick),
    verticalAlignment = Alignment.CenterVertically,
) {
    RadioButton(on, null)
    Column(Modifier.padding(start = 12.dp)) {
        Text(label)
        Hint(hint)
    }
}

/** 入力の途中では反映せず、別の場所へ移ったときに反映する */
@Composable
private fun Field(
    label: String, value: String, number: Boolean = false, secret: Boolean = false, lines: Int = 1, commit: (String) -> Unit,
) {
    var text by remember(value) { mutableStateOf(value) }
    var focused by remember { mutableStateOf(false) }
    OutlinedTextField(
        text, { text = it }, label = { Text(label) }, singleLine = lines == 1, minLines = lines,
        visualTransformation = if (secret) PasswordVisualTransformation() else VisualTransformation.None,
        keyboardOptions = KeyboardOptions(keyboardType = if (number) KeyboardType.Number else if (secret) KeyboardType.Password else KeyboardType.Text),
        modifier = Modifier.fillMaxWidth().onFocusChanged {
            if (focused && !it.isFocused && text != value) commit(text)
            focused = it.isFocused
        },
    )
}

private fun matches(c: Clip, q: String) = q in c.header.originName.lowercase() || when (c.header.kind) {
    Kind.TEXT -> q in c.text.orEmpty().lowercase()
    Kind.IMAGE -> q in "画像"
    Kind.FILES -> c.header.items.any { q in it.name.lowercase() }
}

/** 必要な大きさまで縮めて読み、メモリを使いすぎないようにする */
private fun thumbnail(f: File, max: Int): ImageBitmap? {
    val o = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(f.path, o)
    var k = 1
    while (maxOf(o.outWidth, o.outHeight) / (k * 2) >= max) k *= 2
    return BitmapFactory.decodeFile(f.path, BitmapFactory.Options().apply { inSampleSize = k })?.asImageBitmap()
}

@Composable
private fun ago(ts: Long): String {
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(20_000)
            value = System.currentTimeMillis()
        }
    }
    val s = (now - ts) / 1000
    return when {
        s < 60 -> "たった今"
        s < 3600 -> "${s / 60} 分前"
        s < 86400 -> "${s / 3600} 時間前"
        else -> "${s / 86400} 日前"
    }
}

private fun size(n: Long) = when {
    n < 1024 -> "$n B"
    n < 1024 * 1024 -> "${n / 1024} KB"
    else -> "%.1f MB".format(n / 1048576.0)
}
