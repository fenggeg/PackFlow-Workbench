import {afterEach, describe, expect, it, vi} from 'vitest'
import {
  fetchHolidaySchedule,
  fetchHolidays,
  upcomingHolidays,
  type HolidayItem,
} from './holidayService'

const jsonResponse = (data: HolidayItem[], code = 0, msg = 'success') => ({
  ok: true,
  status: 200,
  json: async () => ({code, msg, data}),
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('holidayService', () => {
  it('合并当年与次年数据并按日期排序去重', async () => {
    const current: HolidayItem[] = [
      {date: '2026-10-01', name: '国庆节', type: 'holiday'},
    ]
    const next: HolidayItem[] = [
      {date: '2027-01-01', name: '元旦', type: 'holiday'},
      {date: '2027-02-05', name: '春节', type: 'holiday'},
      {date: '2026-10-01', name: '国庆节', type: 'holiday'},
    ]
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      return jsonResponse(url.endsWith('/2026') ? current : next)
    })
    vi.stubGlobal('fetch', fetchMock)

    const items = await fetchHolidaySchedule(2026)

    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(items.map((item) => item.date)).toEqual([
      '2026-10-01',
      '2027-01-01',
      '2027-02-05',
    ])
  })

  it('次年数据不可用时降级返回当年数据', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.endsWith('/2027')) {
        return {ok: false, status: 404, json: async () => ({})}
      }
      return jsonResponse([{date: '2026-10-01', name: '国庆节', type: 'holiday'}])
    })
    vi.stubGlobal('fetch', fetchMock)

    const items = await fetchHolidaySchedule(2026)

    expect(items).toHaveLength(1)
    expect(items[0]?.date).toBe('2026-10-01')
  })

  it('两年都失败时抛出错误', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => ({
      ok: false,
      status: 500,
      json: async () => ({}),
    })))

    await expect(fetchHolidaySchedule(2026)).rejects.toThrow('HTTP 500')
  })

  it('接口业务码异常时抛出错误', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => jsonResponse([], 1, '服务异常')))

    await expect(fetchHolidays(2026)).rejects.toThrow('服务异常')
  })

  it('过滤掉格式异常的数据', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({
        code: 0,
        msg: 'success',
        data: [
          {date: '2026-01-01', name: '元旦', type: 'holiday'},
          {date: 'bad-date', name: '异常', type: 'holiday'},
        ],
      }),
    })))

    const items = await fetchHolidays(2026)
    expect(items).toHaveLength(1)
  })

  it('当年节假日已过完时，upcomingHolidays 返回次年安排', () => {
    const items: HolidayItem[] = [
      {date: '2026-10-01', name: '国庆节', type: 'holiday'},
      {date: '2027-01-01', name: '元旦', type: 'holiday'},
      {date: '2027-02-05', name: '春节', type: 'holiday'},
    ]

    const upcoming = upcomingHolidays(items, new Date(2026, 11, 22))

    expect(upcoming.map((item) => item.date)).toEqual([
      '2027-01-01',
      '2027-02-05',
    ])
  })
})
