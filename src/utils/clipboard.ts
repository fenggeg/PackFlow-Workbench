/**
 * 统一文本复制入口：剪贴板不可用时明确抛错，
 * 避免 `navigator.clipboard?.writeText(...)` 静默成功导致“已复制”误报。
 */
export async function copyText(text: string): Promise<void> {
  const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined
  if (!clipboard?.writeText) {
    throw new Error('当前环境不支持剪贴板操作')
  }
  await clipboard.writeText(text)
}
