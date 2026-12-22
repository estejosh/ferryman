package im.ferryman.phone

import org.json.JSONObject

/** `renew`: the phone's permission is missing somewhere or runs out within a week.
 *  `keep`: the main computer does not yet finish setups approved while it was out of reach. */
data class SignerGap(val renew: Boolean = false, val keep: Boolean = false) {
    val any get() = renew || keep
}

/** From `/api/custody`. Nothing is asked of anyone but the owner, nor of an older computer. */
fun signerGap(o: JSONObject): SignerGap =
    if (!o.optBoolean("is_master")) SignerGap()
    else SignerGap(o.optBoolean("phone_due"), o.optBoolean("available") && !o.optBoolean("on"))
