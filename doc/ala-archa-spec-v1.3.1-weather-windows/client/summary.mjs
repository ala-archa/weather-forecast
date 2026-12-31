// Input: parsed /map/v1 responses from a single read plus the selected plan.
// No implicit system clock, no routes, no thresholds, no joint probabilities.
const HOUR = 3600000
const validInt = (x, a, b) => Number.isInteger(x) && x >= a && x <= b
const iso = t => new Date(t).toISOString().replace('.000Z', 'Z')
const disabled = state => ({state, cards: []})

function validPlan(p) {
  if (!p || !validInt(p.row,0,166) || !validInt(p.col,0,166) ||
      !validInt(p.days,1,3) || !validInt(p.hour,0,23) || !validInt(p.length,1,24) ||
      !(p.split == null || validInt(p.split,1,p.length-1)) || ![0,3,6].includes(p.reserve) ||
      typeof p.date !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(p.date)) return false
  const day = Date.parse(p.date + 'T00:00:00Z')
  return Number.isFinite(day) && iso(day).slice(0,10) === p.date &&
    new Date(day).getUTCFullYear() >= 1 &&
    new Date(day + (p.days-1)*24*HOUR).getUTCFullYear() <= 9999
}

function indexByLocalHour(series) {
  const fmt = new Intl.DateTimeFormat('en-CA', {
    timeZone:'Asia/Bishkek', year:'numeric', month:'2-digit', day:'2-digit',
    hourCycle:'h23', hour:'2-digit'
  })
  const out = new Map()
  series.forEach((row,i) => {
    const p = Object.fromEntries(fmt.formatToParts(Date.parse(row.start)).map(x=>[x.type,x.value]))
    const key = [p.year.padStart(4,'0'),p.month,p.day].join('-') + '/' + Number(p.hour)
    out.set(key, out.has(key) ? -1 : i)
  })
  return out
}

// v1 reserves -32768 for missing data. Compare after a round trip, since
// 100 * 0.29 need not be exactly 29 in binary floating point.
function encodable(x, scale, lower) {
  return x >= lower/scale && x <= 32767/scale && Math.round(x*scale)/scale === x
}

// Keep malformed data distinct from null without changing the input row.
function checkedRow(row) {
  const r = {...row, invalid:[]}
  function reject(key) {
    r.invalid.push(key)
    r[key] = null
  }
  if (r.t2!==null && !encodable(r.t2,10,-32767)) reject('t2')
  if (r.wind_speed!==null && (r.wind_speed<0 ||
      r.wind_speed>Math.hypot(3276.7,3276.7))) reject('wind_speed')
  if (r.gust!==null) {
    const margin = 4*Number.EPSILON*Math.max(1,r.wind_speed ?? 0)
    if (!encodable(r.gust,10,0) ||
        (r.wind_speed!==null && r.gust+0.1+margin < r.wind_speed)) reject('gust')
  }
  if (r.precip!==null && !encodable(r.precip,100,0)) reject('precip')
  return r
}

// Whole display blocks only. One block contains at most 24 * 32767 hundredths.
function water(rows, start) {
  const blocks = []
  for (let i=0; i<rows.length;) {
    const length = [24,6,3,1].find(h=>i+h<=rows.length)
    const block = rows.slice(i,i+length)
    const missing = block.some(r=>r.precip===null)
    const sum = missing ? null : block.reduce((s,r)=>s+Math.round(100*r.precip),0)
    const invalid = block.some(r=>r.invalid.includes('precip')) ||
      (sum!==null && !validInt(sum,0,32767*length))
    const mm = missing || invalid ? null : sum/100
    blocks.push({start:iso(start+i*HOUR),hours:length,mm,invalid,
      disaggregated:block.some(r=>(r.flags & 8)!==0)})
    i += length
  }
  return blocks
}

function segment(series, i, length) {
  if (i<0 || i+length>series.length) return {state:'outside'}
  const rows = series.slice(i,i+length)
  const start = Date.parse(rows[0].start)
  const flags = rows.reduce((bits,row)=>bits | row.flags,0)
  const invalid = [...new Set(rows.flatMap(row=>row.invalid))]
  const extreme = (field,fn) => {
    const a = rows.map(row=>row[field])
    const count = a.filter(Number.isFinite).length
    return {count,value:count===length ? fn(...a) : null}
  }
  return {state:'covered', start:iso(start),end:iso(start+length*HOUR),hours:length,
    flags,invalid,proxy:Boolean(flags & 16),temperatureMin:extreme('t2',Math.min),
    windMax:extreme('wind_speed',Math.max),gustMax:extreme('gust',Math.max),
    precipBlocks:water(rows,start)}
}

// The caller validates the v1 schemas, stream, kind and authorized serving mode.
// Only the full visible point series is accepted. Never fetch hidden frames.
export function summarize({status:s,manifest:m,point:q,plan:p}) {
  if (!validPlan(p)) return disabled('invalid_plan')
  if (!s) return disabled('reload')
  if (['clock_unknown','expired','empty'].includes(s.state)) return disabled(s.state)
  if (!m || !q || m.schema!==1 || s.stream!==m.stream || !Number.isSafeInteger(s.seq) ||
      s.seq<1 || s.seq!==m.seq || q.seq!==m.seq || q.col!==p.col || q.row!==p.row ||
      !validInt(m.hours,72,84) || !Array.isArray(q.series)) return disabled('reload')
  const anchor = Date.parse(m.anchor), now = Date.parse(s.now)
  const age = Math.floor((now-anchor)/HOUR)
  const expected = age<3 ? 'fresh' : age<6 ? 'aging' : 'stale'
  if (!Number.isFinite(now) || !Number.isFinite(anchor) || anchor%HOUR!==0 ||
      !validInt(age,0,m.hours-1) || s.state!==expected || s.first_offset!==age ||
      s.usable_hours!==Math.min(72,m.hours-age) || q.series.length!==s.usable_hours)
    return disabled('reload')
  if (q.z_m===null) return disabled('no_dem')
  for (let i=0;i<q.series.length;i++) {
    const r = q.series[i]
    if (!r || Date.parse(r.start)!==anchor+(age+i)*HOUR || !validInt(r.flags,0,1023) ||
        Boolean(r.flags & 64)!==(m.kind==='synthetic') ||
        ['t2','wind_speed','gust','precip'].some(k=>r[k]!==null &&
          (!Number.isFinite(r[k]) || r[k]===-32768))) return disabled('reload')
  }
  const series = q.series.map(checkedRow)
  const index = indexByLocalHour(series)
  const cards = []
  for (let d=0;d<p.days;d++) {
    // Civil date arithmetic only. Resolve the actual start from the zoned time index.
    const date = iso(Date.parse(p.date+'T00:00:00Z')+24*d*HOUR).slice(0,10)
    const i = index.get(date+'/'+p.hour) ?? -1
    const main = segment(series,i,p.length)
    if (main.state!=='covered') {
      cards.push({date,hour:p.hour,main,stages:[],reserve:null})
      continue
    }
    const stages = p.split==null ? [] : [
      segment(series,i,p.split), segment(series,i+p.split,p.length-p.split)]
    const reserve = p.reserve ? segment(series,i+p.length,p.reserve) : null
    cards.push({date,hour:p.hour,currentHour:i===0,main,stages,reserve})
  }
  return {state:s.state,kind:m.kind,stream:s.stream,seq:s.seq,first:s.first_offset,
    usable:s.usable_hours,row:p.row,col:p.col,z_m:q.z_m,cards}
}
