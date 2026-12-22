-- SPDX-License-Identifier: MIT
-- Pure month-grid helpers. Months are 1-based; weekdays are 0 (Sunday) to 6 (Saturday); `today` is "YYYY-MM-DD" or "".
local M={}
local OFFSETS={0,3,2,5,0,3,5,1,4,6,2,4}

-- Day of week by Sakamoto's method.
function M.weekday(year,month,day)
    local y=month<3 and year-1 or year
    return (y+y//4-y//100+y//400+OFFSETS[month]+day)%7
end

-- The month `delta` months from year/month, as year, month.
function M.step(year,month,delta)
    local index=year*12+(month-1)+delta
    return index//12,index%12+1
end

local function length(year,month)
    local leap=year%4==0 and (year%100~=0 or year%400==0)
    return month==2 and (leap and 29 or 28) or (({31,28,31,30,31,30,31,31,30,31,30,31})[month])
end

-- 42 cells {day,in_month,is_today,year,month}, starting on the last `first_weekday` on or before the 1st.
function M.grid(year,month,first_weekday,today)
    local lead=(M.weekday(year,month,1)-first_weekday)%7
    local cells={}
    for i=0,41 do
        local y,m,d=year,month,i-lead+1
        if d<1 then
            y,m=M.step(year,month,-1)
            d+=length(y,m)
        elseif d>length(year,month) then
            d-=length(year,month)
            y,m=M.step(year,month,1)
        end
        local in_month=y==year and m==month
        cells[i+1]={day=d,in_month=in_month,year=y,month=m,
            is_today=in_month and string.format("%04d-%02d-%02d",y,m,d)==today}
    end
    return cells
end

return M
