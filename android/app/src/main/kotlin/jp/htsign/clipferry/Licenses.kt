package jp.htsign.clipferry

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

/** 同じ名前のライセンスの本文の集まり */
data class License(val name: String, val texts: List<LicenseText>)

/** 1 つの本文と、それが当たるライブラリ */
data class LicenseText(val libraries: String, val body: String)

/** AboutLibraries の JSON を、ライセンス名の順にまとめる。本文の無いライセンスは除く */
fun parseLicenses(json: String): List<License> {
    val root = Json.parseToJsonElement(json).jsonObject
    val libraries = root.getValue("libraries").jsonArray.map { it.jsonObject }
    return root.getValue("licenses").jsonObject.mapNotNull { (id, element) ->
        val license = element.jsonObject
        val body = license["content"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() } ?: return@mapNotNull null
        val names = libraries
            .filter { library -> library.getValue("licenses").jsonArray.any { it.jsonPrimitive.content == id } }
            .map { library ->
                listOfNotNull(library["name"], library["artifactVersion"]).joinToString(" ") { it.jsonPrimitive.content }
            }
        license.getValue("name").jsonPrimitive.content to LicenseText(names.joinToString("、"), body)
    }.groupBy({ it.first }, { it.second }).toSortedMap().map { License(it.key, it.value) }
}
