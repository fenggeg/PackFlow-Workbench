export interface HolidayItem {
  date: string
  name: string
  type: 'holiday' | 'workday'
}

interface HolidayResponse {
  code: number
  msg: string
  data: HolidayItem[]
}

const API_BASE = 'https://api.apisbo.com/holidays/year'

const isValidHolidayItem = (item: unknown): item is HolidayItem => {
  if (!item || typeof item !== 'object') return false
  const candidate = item as Partial<HolidayItem>
  return (
    typeof candidate.date === 'string'
    && /^\d{4}-\d{2}-\d{2}$/.test(candidate.date)
    && typeof candidate.name === 'string'
    && (candidate.type === 'holiday' || candidate.type === 'workday')
  )
}

export async function fetchHolidays(year: number): Promise<HolidayItem[]> {
  const res = await fetch(`${API_BASE}/${year}`)
  if (!res.ok) {
    throw new Error(`节假日接口请求失败：HTTP ${res.status}`)
  }
  const json = (await res.json()) as HolidayResponse
  if (json.code !== 0) {
    throw new Error(`节假日接口返回错误：${json.msg}`)
  }
  if (!Array.isArray(json.data)) {
    return []
  }
  return json.data.filter(isValidHolidayItem)
}

/**
 * 拉取指定年份及次年的节假日安排并合并。
 *
 * 当年法定节假日过完后（或接口当年数据缺失时），首页仍应能展示次年安排。
 * 次年数据未公布/请求失败时降级为只返回当年可用数据；两年都失败才抛错。
 */
export async function fetchHolidaySchedule(year: number): Promise<HolidayItem[]> {
  const [currentYear, nextYear] = await Promise.allSettled([
    fetchHolidays(year),
    fetchHolidays(year + 1),
  ])
  if (currentYear.status === 'rejected' && nextYear.status === 'rejected') {
    const reason = currentYear.reason
    throw reason instanceof Error ? reason : new Error(String(reason))
  }

  const seen = new Set<string>()
  const merged: HolidayItem[] = []
  for (const result of [currentYear, nextYear]) {
    if (result.status !== 'fulfilled') continue
    for (const item of result.value) {
      if (seen.has(item.date)) continue
      seen.add(item.date)
      merged.push(item)
    }
  }
  return merged.sort((left, right) => left.date.localeCompare(right.date))
}

/** 过滤出今天及之后的节假日/调休，并按日期升序排列 */
export function upcomingHolidays(items: HolidayItem[], today: Date): HolidayItem[] {
  const start = new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime()
  return items
    .filter((item) => {
      const [year, month, day] = item.date.split('-').map(Number)
      const time = new Date(year, month - 1, day).getTime()
      return Number.isFinite(time) && time >= start
    })
    .sort((left, right) => left.date.localeCompare(right.date))
}
