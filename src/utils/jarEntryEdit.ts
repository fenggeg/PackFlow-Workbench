/**
 * 归档条目是否允许进入编辑。
 *
 * `read_jar_entry` 单条目最多读取 1 MB，超出时内容被截断但仍会返回文本；
 * 若允许编辑保存，截断后的草稿会覆盖归档中的完整条目，造成静默丢数据。
 * 因此只读判断集中在这里，视图层必须复用同一条件。
 */
export function isJarEntryEditable(entry: {content?: string; truncated: boolean}): boolean {
  return !entry.truncated && entry.content !== undefined
}
