package com.audioshare.ultra.ui

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Immutable
data class LaunchableAppItem(
    val packageName: String,
    val label: String,
    val uid: Int
)

/**
 * Queries Play-safe launchable apps (matching the manifest `<queries>` launcher
 * intent) excluding AudioShare Ultra itself.
 */
fun queryLaunchableApps(context: Context): List<LaunchableAppItem> {
    val pm = context.packageManager
    val launcherIntent = Intent(Intent.ACTION_MAIN).apply {
        addCategory(Intent.CATEGORY_LAUNCHER)
    }
    val resolved = runCatching {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            pm.queryIntentActivities(launcherIntent, PackageManager.ResolveInfoFlags.of(0L))
        } else {
            @Suppress("DEPRECATION")
            pm.queryIntentActivities(launcherIntent, 0)
        }
    }.getOrDefault(emptyList())

    val selfPkg = context.packageName
    val selfUid = Process.myUid()
    val byPackage = LinkedHashMap<String, LaunchableAppItem>()
    for (info in resolved) {
        val activityInfo = info.activityInfo ?: continue
        val pkg = activityInfo.packageName ?: continue
        if (pkg == selfPkg || byPackage.containsKey(pkg)) continue
        val uid = activityInfo.applicationInfo?.uid ?: continue
        if (uid <= 0 || uid == selfUid) continue
        val label = runCatching { info.loadLabel(pm)?.toString()?.trim() }
            .getOrNull()
            .orEmpty()
            .ifBlank { pkg }
        byPackage[pkg] = LaunchableAppItem(packageName = pkg, label = label, uid = uid)
    }
    return byPackage.values.sortedBy { it.label.lowercase() }
}

/**
 * Resolves persisted package names to their current Android UIDs for
 * `AudioPlaybackCaptureConfiguration.Builder.addMatchingUid`, filtering out
 * AudioShare Ultra's own UID and any uninstalled packages.
 */
fun resolveSelectedUids(context: Context, selectedPackages: Set<String>): IntArray {
    if (selectedPackages.isEmpty()) return IntArray(0)
    val pm = context.packageManager
    val selfPkg = context.packageName
    val selfUid = Process.myUid()
    val uids = LinkedHashSet<Int>()
    for (pkg in selectedPackages) {
        if (pkg.isBlank() || pkg == selfPkg) continue
        val appInfo = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getApplicationInfo(pkg, PackageManager.ApplicationInfoFlags.of(0L))
            } else {
                @Suppress("DEPRECATION")
                pm.getApplicationInfo(pkg, 0)
            }
        }.getOrNull() ?: continue
        if (appInfo.uid > 0 && appInfo.uid != selfUid) {
            uids.add(appInfo.uid)
        }
    }
    return uids.toIntArray()
}

@Composable
fun AppAudioSourcePickerDialog(
    selectedPackages: Set<String>,
    onConfirm: (Set<String>) -> Unit,
    onDismiss: () -> Unit
) {
    val context = LocalContext.current
    var apps by remember { mutableStateOf<List<LaunchableAppItem>>(emptyList()) }
    var loading by remember { mutableStateOf(true) }
    var searchQuery by rememberSaveable { mutableStateOf("") }
    var draftSelection by rememberSaveable(
        selectedPackages,
        stateSaver = listSaver<Set<String>, String>(
            save = { it.toList() },
            restore = { it.toSet() }
        )
    ) { mutableStateOf(selectedPackages) }

    LaunchedEffect(context) {
        loading = true
        apps = withContext(Dispatchers.IO) { queryLaunchableApps(context) }
        loading = false
    }

    val filteredApps = remember(apps, searchQuery) {
        val q = searchQuery.trim()
        if (q.isEmpty()) {
            apps
        } else {
            apps.filter {
                it.label.contains(q, ignoreCase = true) ||
                    it.packageName.contains(q, ignoreCase = true)
            }
        }
    }

    val tokens = LocalStudioTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = tokens.surface1,
        titleContentColor = tokens.textPrimary,
        textContentColor = tokens.textSecondary,
        shape = RoundedCornerShape(24.dp),
        title = {
            Text(
                text = "Select Apps to Capture",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold
            )
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Text(
                    text = "Leave all unchecked to capture Full Device Audio. Some DRM-protected apps may block internal audio capture.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
                OutlinedTextField(
                    value = searchQuery,
                    onValueChange = { searchQuery = it },
                    label = { Text("Filter apps") },
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    colors = flagshipTextFieldColors(),
                    modifier = Modifier.fillMaxWidth()
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = if (draftSelection.isEmpty()) {
                            "Mode: All Apps (Full Device)"
                        } else {
                            "${draftSelection.size} app(s) selected"
                        },
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.secondary
                    )
                    if (draftSelection.isNotEmpty()) {
                        TextButton(onClick = { draftSelection = emptySet() }) {
                            Text("All Apps")
                        }
                    }
                }
                HorizontalDivider(color = tokens.borderHair)
                if (loading) {
                    Text(
                        text = "Loading installed apps...",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(vertical = 12.dp)
                    )
                } else if (filteredApps.isEmpty()) {
                    Text(
                        text = "No matching launchable apps found.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(vertical = 12.dp)
                    )
                } else {
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 300.dp)
                    ) {
                        items(filteredApps, key = { it.packageName }) { app ->
                            val checked = app.packageName in draftSelection
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        draftSelection = if (checked) {
                                            draftSelection - app.packageName
                                        } else {
                                            draftSelection + app.packageName
                                        }
                                    }
                                    .padding(vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Checkbox(
                                    checked = checked,
                                    onCheckedChange = { isChecked ->
                                        draftSelection = if (isChecked) {
                                            draftSelection + app.packageName
                                        } else {
                                            draftSelection - app.packageName
                                        }
                                    }
                                )
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = app.label,
                                        style = MaterialTheme.typography.bodyMedium,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                    Text(
                                        text = app.packageName,
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                }
                            }
                        }
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { onConfirm(draftSelection) }) {
                Text("Save")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        }
    )
}
