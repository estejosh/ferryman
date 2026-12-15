package im.ferryman.phone

/**
 * One decision filed in many projects (`policy --ask --all`) shows as one card, not 34.
 * Cards group when they have the same kind, the same options, and the same words once the
 * asking project's name is taken out. A card that matches no other stays a group of one.
 */
object Groups {
    private const val FOR = "\u0000F" // "of/for/in <project>"
    private const val ALL = "\u0000A" // "<project>" anywhere else

    private fun named(project: String) = """${Regex.escape(project)}(?![\w-])"""

    /** [text] with [project]'s name taken out, so the same question from two projects reads the same. */
    fun normal(text: String, project: String): String {
        if (project.isBlank()) return text
        return text
            .replace(Regex("""(?i)\b(?:of|for|in)\s+${named(project)}"""), FOR)
            .replace(Regex("""(?i)(?<![\w-])${named(project)}"""), ALL)
    }

    /** The cards to show, in the order the questions came: same-action questions across projects together. */
    fun group(items: List<Item>): List<List<Item>> =
        items.groupBy { Triple(it.kind, it.options, normal("${it.title}\n${it.why}", it.project)) }.values.toList()

    private fun projects(group: List<Item>) = group.map { it.project }.distinct().size

    /** [text] from the group's first card, its project's name replaced by "all N projects". */
    private fun say(text: String, group: List<Item>): String {
        val n = projects(group)
        return normal(text, group[0].project).replace(FOR, "for all $n projects").replace(ALL, "all $n projects")
    }

    /** The group as one card: the first line as title, the rest as why, "N projects" asking. A single is itself. */
    fun merged(group: List<Item>): Item {
        if (group.size == 1) return group[0]
        val first = group[0]
        val text = "${first.title}\n${first.why}".trim()
        return Item(
            "${projects(group)} projects", first.id,
            say(text.substringBefore('\n'), group), say(text.substringAfter('\n', ""), group).trim(),
            first.options, first.kind, first.details,
        )
    }

    /** What the group does, for the fingerprint prompt: the first line, no project, up to its colon. */
    fun action(group: List<Item>): String =
        normal(group[0].title.substringBefore('\n'), group[0].project)
            .replace(FOR, "").replace(ALL, "").substringBefore(':').replace(Regex("""\s+"""), " ").trim()
}
