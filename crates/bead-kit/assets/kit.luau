-- SPDX-License-Identifier: MIT
-- Framework components. Palette roles are supplied by the existing Orient palette.
return function(ui, tokens)
    -- Durations: the framework's named tokens (ui.motion.duration) plus the kit's own.
    local motion = table.clone(ui.motion.duration)
    motion.color, motion.state, motion.text = .200, .120, .400
    motion.panel = ui.motion.panel -- the panel profile: speed, open_min, open_max, close, leave_ms
    -- Review metrics in logical px (spec 0274): the corner radii and type sizes tiles, rows and chips share.
    local metrics={radius=table.freeze{panel=24,tile=18,row=12,chip=18},text=table.freeze{caption=12,label=13,body=14,title=16}}
    local kit = {tokens=tokens, motion=table.freeze(motion), metrics=table.freeze(metrics)}
    -- Press feedback (spec 0280): the hover tint one step deeper while the pointer is down on the node
    -- (`pressed_fill`), and a .97 scale (`press_scale`); both are paint-only, no Luau run per press.
    local function hover_tint(base) return ui.tint(base,"onSurface",.08) end
    local function press_tint(base) return ui.tint(base,"onSurface",.12) end
    -- Label box beside an icon: the glyph baseline sits `ascent` (about 1.03 em) below the box top, so the cap
    -- height centres in a box of about 1.35 em; a taller box leaves the label above the icon's centre.
    local function label_h(size) return math.ceil(size*1.35) end
    local function value(v, fallback)
        if v == nil then return fallback end
        return ui.resolve_for_check(v)
    end
    local function props(p, defaults, skip)
        local out = table.clone(defaults or {})
        for k,v in p do if not skip or not skip[k] then out[k]=v end end
        return out
    end
    local function edge(p)
        local e=p.edge or "top"
        assert(e=="top" or e=="bottom" or e=="left" or e=="right", "edge needs top/bottom/left/right")
        return e
    end
    -- A plain label is centred, unless the button has parts of its own or places it with `padding_left`.
    function kit.Button(p)
        local plain=p.text~=nil and p.padding_left==nil and p[1]==nil
        return ui.Button(props(p,{text_align=plain and "center" or nil,height=40,padding=tokens.spacing.sm,radius=tokens.radii.small,press_scale=.97,
            font_size=tokens.text.body*4/3,fill="surfaceContainer",color="onSurface",hover_fill="surfaceContainerHigh"}))
    end
    function kit.IconButton(p)
        return kit.Button(props(p,{width=40,padding=0,text_align="center",family=tokens.fonts.icon,font_size=tokens.icons.large*4/3}))
    end
    function kit.StatusIcon(p) return kit.Button(p) end
    -- A 38x22 track in a 46x32 hit box (B0488). On: a secondaryContainer track with an 18 px primary knob (the
    -- owner's preference, readable in the Orient palette); off: an outlined track with a 14 px outline knob.
    function kit.Switch(p)
        local checked=value(p.checked,false)
        local opacity=p.on_activate~=nil and 1 or .4
        local out=props(p,{width=46,height=32,padding=0,fill="transparent",
            radius=16,hover_fill="transparent",selected_fill="transparent",clip_children=true,
            aria_label=checked and "On" or "Off"},{checked=true})
        local knob=checked and 18 or 14
        out[1]=ui.Box{id="track",position="absolute",left=4,top=5,width=38,height=22,radius=11,border_width=1,
            fill=ui.alpha(checked and "secondaryContainer" or "surfaceContainerHighest",opacity),
            border_color=ui.alpha(checked and "secondaryContainer" or "outline",opacity),
            ui.Box{id="thumb",position="absolute",left=checked and 18 or 4,top=(22-knob)/2,width=knob,height=knob,radius=knob/2,
                fill=ui.alpha(checked and "primary" or "outline",opacity)}}
        return kit.Button(out)
    end
    -- A rounded track, filled part, and handle, all inset 6 px.
    -- A horizontal two-colour fill blending `from` into `to`: a flat `from` bar with
    -- round ends, and, while `tokens.gradients` is enabled and the bar is long
    -- enough, the interior blended in equal steps by laying `to` over it at rising alpha. Roles are palette
    -- names; `opacity` dims the whole fill. Off or short or dimmed, it is the flat `from` bar.
    function kit.Fill(p)
        local w,h,r=p.width,p.height,p.radius or p.height/2
        local opacity=p.opacity or 1
        local cap=2*r
        local out=props(p,{},{from=true,to=true,opacity=true})
        if tokens.gradients==false or opacity<1 or w<2*cap+4 then
            out.fill=ui.alpha(p.from,opacity)
            return ui.Box(out)
        end
        local inner=w-2*cap
        local steps=math.min(24,math.max(2,math.floor(inner/5)))
        local kids={ui.Box{id="from",position="absolute",left=0,top=0,width=cap+1,height=h,radius=r,fill=p.from},
            ui.Box{id="body",position="absolute",left=r,top=0,width=w-2*r,height=h,fill=p.from}}
        -- Each step lays `to` over everything from its left edge to the right end, so there is no seam to see; its alpha
        -- is what lifts the blend from the previous step's share to its own.
        local before=0
        for i=0,steps-1 do
            local t=(r+(i+.5)*(w-2*r)/steps)/w
            local alpha=1-(1-t)/(1-before)
            before=t
            local left=r+i*(w-2*r)/steps
            kids[#kids+1]=ui.Box{id="step-"..i,position="absolute",left=left,top=0,width=w-r-left,height=h,fill=ui.alpha(p.to,alpha)}
        end
        kids[#kids+1]=ui.Box{id="to",position="absolute",left=w-cap-1,top=0,width=cap+1,height=h,radius=r,fill=p.to}
        for i,node in ipairs(kids) do out[i]=node end
        return ui.Box(out)
    end
    local function slider_range(p)
        local lo,hi=p.min or 0,p.max or 100
        local first=p.change_arg and p.change_arg(lo) or lo
        local last=p.change_arg and p.change_arg(hi) or hi
        local key=(p.id or "").."|"..(p.on_change or "").."|"..typeof(first)..":"..tostring(first).."|"..typeof(last)..":"..tostring(last)
        return lo,hi,key
    end
    local function slider_label(p,value)
        local format=p.local_label and p.local_label.format
        if type(format)~="table" or type(format.prefix)~="string" or (format.suffix~=nil and type(format.suffix)~="string") then
            return tostring(value)
        end
        local precision=format.precision or 0
        if type(precision)~="number" or precision%1~=0 or precision<0 or precision>6 then
            return tostring(value)
        end
        return format.prefix..string.format("%."..precision.."f",value)..(format.suffix or "")
    end
    -- Use the same action-derived key as Slider, and retain source wording when no preview is active.
    function kit.SliderValue(p,fallback)
        if type(p.local_label)~="table" then return fallback or "" end
        local lo,hi,key=slider_range(p)
        local preview=ui.preview_value(key,lo-1)
        if preview>=lo and preview<=hi then
            return slider_label(p,preview)
        end
        return fallback or ""
    end
    -- Without `on_change` (or with `enabled=false`) the same drawing shows at 35 % and takes no input.
    function kit.Slider(p)
        local lo,hi,key=slider_range(p)
        local step=p.step or (hi-lo)/20
        assert(hi>lo and step>0 and math.ceil((hi-lo)/step)<=256,"invalid slider range/step")
        local source=value(p.value,lo)
        local current=math.clamp(ui.preview_value(key,source),lo,hi)
        local width=p.width or 240
        local inset,height=6,30
        -- At least the thumb's 8 px, so a too-narrow slider still loads (B0630a).
        local avail=math.max(8,width-2*inset)
        local fraction=(current-lo)/(hi-lo)
        local live=p.enabled~=false and p.on_change~=nil
        local opacity=live and 1 or .35
        local children={}
        if live then
            local argument=p.change_arg and p.change_arg(current) or current
            local count=math.ceil((hi-lo)/step)
            for i=0,count do
                local n=math.min(hi,lo+i*step)
                children[i+1]=ui.Button{drag=true,preview_key=key,preview_value=n,preview_inset=inset+4,id="value-"..i,grow=1,shrink=0,height=height,padding=0,radius=2,
                    preview_source=source,preview_tolerance=p.echo_tolerance or (hi-lo)*.005,
                    preview_expected=p.echo_value and p.echo_value(current) or current,
                    pointer_arg=argument,
                    fill=ui.alpha("surface",0),aria_label=(p.label or "Value").." "..n,
                    on_activate=ui.action(p.on_change,p.change_arg and p.change_arg(n) or n),
                    ui.Box{id="hit",width="100%",height="100%",fill=ui.alpha("surface",0)}}
            end
        end
        return ui.Box{id=p.id,width=width,height=height,position=p.position,left=p.left,top=p.top,
            ui.Box{id="track",position="absolute",left=inset,top=12,width=avail,height=6,radius=3,fill="surfaceContainerHighest"},
            kit.Fill{id="level",position="absolute",left=inset,top=12,width=4+fraction*(avail-8),height=6,radius=3,
                from="primaryVivid",to="secondaryVivid",opacity=opacity},
            ui.Box{id="thumb",metadata={{pointer_motion={key=key,origin=inset,argument=p.pointer_format,label=p.local_label,travel=avail-8,fraction=fraction,fill={id="level",minimum=4,radius=3,gradient_min=16,from=ui.alpha("primaryVivid",opacity),to=ui.alpha(tokens.gradients~=false and "secondaryVivid" or "primaryVivid",opacity)}}}},position="absolute",left=inset+fraction*(avail-8),top=7,width=8,height=16,radius=3,fill=ui.alpha("primaryVivid",opacity)},
            live and ui.Row(props(children,{id="hits",width="100%",height=height,gap=0})) or nil}
    end
    function kit.Tile(p)
        return ui.Row{id=p.id,gap=tokens.spacing.sm,fill="surfaceContainer",radius=tokens.radii.medium,
            kit.Button{id="toggle",text=p.text,grow=1,on_activate=p.on_toggle},
            kit.IconButton{id="detail",text="chevron_right",aria_label="Details",on_activate=p.on_detail}}
    end
    -- Control tiles: one rounded frame, four kinds. `on` fills a toggle, `available=false` dims and
    -- disarms it. Callers pass plain values and ready-made actions; sizes come from the scale.
    local glyph_size=tokens.icons.large*4/3
    local function ink(p)
        if p.available==false then return "onSurfaceVariant" end
        return p.on and "onPrimaryContainer" or "onSurface"
    end
    local function glyph(id,name,color,size)
        size=size or glyph_size
        return ui.Text{id=id,text=name,family=tokens.fonts.icon,font_size=size,width=size+2,height=24,shrink=0,color=color}
    end
    -- Tile geometry: icon at 14, text from 44, 8 px right margin (24 more for a navigation
    -- chevron that sits 12 from the edge), 3 px between label and detail, a 1 px outline, radius `metrics.radius.tile`.
    local tile_glyph=(tokens.icons.large-1)*4/3
    local function tile(p,kind)
        local color,armed=ink(p),p.available~=false
        local pad=tokens.spacing.lg
        local main_w=p.width-(p.on_detail and 40 or 0)
        local small=metrics.text.caption
        local radius=metrics.radius.tile
        local body
        if p.stacked then
            body=ui.Column{id="body",width=main_w,height=p.height,padding_top=9,gap=tokens.spacing.xs,align="center",
                ui.Text{id="icon",text=p.icon,family=tokens.fonts.icon,font_size=tile_glyph,width=main_w,height=24,text_align="center",color=color},
                ui.Text{id="label",text=p.label,width=main_w-2*tokens.spacing.xs,height=18,font_size=small,font_weight=500,text_align="center",color=color}}
        else
            local text_x=44
            local text_w=math.max(0,main_w-text_x-tokens.spacing.sm-(kind=="link" and tile_glyph+tokens.spacing.sm or 0))
            local labels={ui.Text{id="label",text=p.label,width=text_w,height=18,font_size=metrics.text.body,font_weight=600,color=color}}
            if p.detail and p.detail~="" then
                -- Network and Bluetooth names may take a second line; height follows the estimated wrap.
                local lines=p.detail_lines and (#p.detail*small*.5>text_w and 2 or 1) or 1
                labels[2]=ui.Text{id="detail",text=p.detail,width=text_w,height=lines*16,font_size=small,
                    color=armed and p.on and "onPrimaryContainer" or "onSurfaceVariant"}
            end
            local children={glyph("icon",p.icon,color,tile_glyph),ui.Column(props(labels,{id="labels",width=text_w,gap=3}))}
            if kind=="link" then
                children[3]=ui.Text{id="chevron",position="absolute",left=main_w-12-tile_glyph,top=(p.height-24)/2,
                    text="chevron_right",family=tokens.fonts.icon,font_size=tile_glyph,width=tile_glyph+2,height=24,color=color}
            end
            body=ui.Row{id="body",width=main_w,height=p.height,padding_left=pad,gap=text_x-pad-tile_glyph-2,align="center",table.unpack(children)}
        end
        local kids={kit.Button{id="main",width=main_w,height=p.height,padding=0,radius=radius,fill="transparent",press_scale=1,
            hover_fill=ui.alpha("onSurface",.08),pressed_fill=ui.alpha("onSurface",.12),aria_label=p.aria_label or p.label,on_activate=armed and p.on_activate or nil,body}}
        if p.on_detail then
            kids[2]=kit.Button{id="detail-open",width=40,height=p.height,padding=0,radius=radius,fill="transparent",press_scale=1,
                hover_fill=ui.alpha("onSurface",.08),pressed_fill=ui.alpha("onSurface",.12),aria_label=p.detail_label or p.label,on_activate=p.on_detail,
                ui.Row{id="chevron-row",width=40,height=p.height,align="center",justify="center",glyph("chevron","chevron_right",color)}}
        end
        -- The whole tile scales while either of its buttons is pressed.
        return ui.Row(props(kids,{id=p.id,width=p.width,height=p.height,radius=radius,align="center",press_scale=.97,
            position=p.position,left=p.left,top=p.top,border_width=1,border_color=ui.alpha("outline",armed and .12 or .06),
            fill=armed and (p.on and "primaryContainer" or "surfaceContainer") or ui.alpha("surfaceContainer",.4)}))
    end
    function kit.ToggleTile(p) return tile(p,"toggle") end
    function kit.LinkTile(p) return tile(props(p,{on=false,detail_lines=true}),"link") end
    function kit.ButtonTile(p) return tile(props(p,{on=false,stacked=true}),"button") end
    -- Level control (56 tall, radius 18): the caption (`caption`, else `label`) on top at 46, a
    -- 32 px icon button (mute) at 8, the stepped slider at 42, the value text 40 from the right and the details
    -- chevron 4 from it. The slider is drawn dimmed and takes no input when no `on_change` action is given.
    function kit.SliderTile(p)
        local color,armed=ink({available=p.available}),p.available~=false
        local W,H=p.width,p.height
        local detail=p.on_detail~=nil
        local edge=detail and 40 or 8
        -- Optional end slot (`end_icon`, `on_end`, `end_color`): a 28 px round icon button, e.g. mute or mic.
        local right=edge+(p.end_icon and 36 or 0)
        local local_label=p.local_label
        if local_label==nil and p.detail and p.detail~="" then
            local_label={id="../value",format={prefix="",suffix="%",precision=0}}
        end
        local slider_props={id="level",position="absolute",left=42,top=23,width=math.max(0,W-90-right),
            value=p.value,min=0,max=100,step=p.step or 5,label=p.label,enabled=armed,on_change=p.on_change,change_arg=p.change_arg,
            echo_value=p.echo_value,echo_tolerance=p.echo_tolerance,pointer_format=p.pointer_format,
            local_label=local_label}
        local control=kit.Slider(slider_props)
        local kids={
            ui.Text{id="label",position="absolute",left=46,top=7,width=math.max(0,W-46-(detail and 86 or 54)),height=16,font_size=metrics.text.caption,
                color="onSurfaceVariant",text=p.caption or p.label},
            kit.IconButton{id="toggle",position="absolute",left=8,top=17,width=32,height=32,padding=0,radius=tokens.radii.full,
                font_size=17*4/3,text=p.icon,fill="transparent",hover_fill=ui.alpha("onSurface",.08),color=armed and "primary" or "onSurfaceVariant",
                aria_label=p.toggle_label or p.label,on_activate=armed and p.on_toggle or nil},
            control,
            ui.Text{id="value",position="absolute",left=W-right-48,top=29,width=48,height=20,text_align="right",
                font_size=metrics.text.caption,color="onSurfaceVariant",text=kit.SliderValue(slider_props,p.detail or "")}}
        if detail then
            kids[#kids+1]=kit.IconButton{id="detail",position="absolute",left=W-36,top=22,width=32,height=32,padding=0,radius=tokens.radii.full,
                font_size=17*4/3,text="chevron_right",fill="transparent",hover_fill=ui.alpha("onSurface",.08),color=armed and "onSurface" or "onSurfaceVariant",
                aria_label=p.detail_label or p.label,on_activate=armed and p.on_detail or nil}
        end
        if p.end_icon then
            kids[#kids+1]=kit.IconButton{id="end",position="absolute",left=W-edge-28,top=24,width=28,height=28,padding=0,radius=tokens.radii.full,
                font_size=15*4/3,text=p.end_icon,fill="transparent",hover_fill=ui.alpha("onSurface",.08),color=armed and (p.end_color or "onSurfaceVariant") or "onSurfaceVariant",
                aria_label=p.end_label or p.end_icon,on_activate=armed and p.on_end or nil}
        end
        return ui.Box(props(kids,{id=p.id,width=W,height=H,radius=metrics.radius.tile,fill=ui.alpha("surfaceContainer",.65)}))
    end
    -- Packs tiles into rows by size: `sizes[size]={per_row,height}`; a tile is
    -- `{size,build=function(width,height) return node end}`. A change of size starts a new row. Returns the
    -- column and its height.
    function kit.TileGrid(p)
        local rows,current={},nil
        for _,t in ipairs(p.tiles) do
            local spec=p.sizes[t.size]
            if not current or current.size~=t.size or #current.items>=spec.per_row then
                current={size=t.size,items={}}
                table.insert(rows,current)
            end
            table.insert(current.items,t)
        end
        local out,total={},0
        for i,row in ipairs(rows) do
            local spec=p.sizes[row.size]
            -- A short last row shares the whole available width.
            local cell=(p.width-p.gap*(#row.items-1))/#row.items
            local kids={}
            for j,t in ipairs(row.items) do kids[j]=t.build(cell,spec.height) end
            out[i]=ui.Row(props(kids,{id="row-"..i,width=p.width,height=spec.height,gap=p.gap}))
            total=total+spec.height+(i>1 and p.gap or 0)
        end
        return ui.Column(props(out,{id=p.id,width=p.width,height=total,gap=p.gap})),total
    end
    -- Rows the reader can reorder by dragging: one drag button per item under a single parent, so a
    -- press-and-move over another row fires that row's `on_touch` action (`bead.pressed` tells a new
    -- gesture from a continuing one). `items` are `{id,build=function(width,height) return node end}`;
    -- `remove` optionally builds a button per row, laid over its right end.
    function kit.ReorderList(p)
        local slots,overlay={},{}
        local pitch=p.item_height+p.gap
        for i,item in ipairs(p.items) do
            slots[i]=kit.Button{drag=true,id="slot-"..i,width=p.width,height=p.item_height,padding=0,radius=tokens.radii.medium,
                fill="surfaceContainer",hover_fill="surfaceContainerHigh",aria_label=item.label,on_activate=ui.action(p.on_touch,item.id),
                item.build(p.width,p.item_height)}
            if p.remove then
                overlay[i]=ui.Box{id="over-"..i,position="absolute",left=p.width-p.item_height,top=(i-1)*pitch,width=p.item_height,height=p.item_height,
                    p.remove(item,p.item_height)}
            end
        end
        local height=math.max(0,#p.items*pitch-p.gap)
        local children={ui.Column(props(slots,{id="slots",width=p.width,height=height,gap=p.gap}))}
        for _,node in ipairs(overlay) do table.insert(children,node) end
        return ui.Box(props(children,{id=p.id,width=p.width,height=height}))
    end
    function kit.SegmentedControl(p)
        local children={};local selected=value(p.value,"")
        for i,item in p.items do
            children[i]=kit.Button{id=item.id,text=item.label,grow=1,selected=item.id==selected,
                fill=item.id==selected and "primaryContainer" or "surfaceContainer",
                hover_fill=item.id==selected and hover_tint("primaryContainer") or nil,
                on_activate=ui.action(p.on_change,item.id)}
        end
        return ui.Row(props(children,{id=p.id,gap=tokens.spacing.xs}))
    end
    -- Pill segment (spec 0274): a `surfaceContainerHigh` track with one full-radius option each, the
    -- selected one `primary`. `options` are `{id,label,selected?,enabled?}`; `value` marks the selected id
    -- when options do not. `on_change` is an action name that receives the option id.
    function kit.Segment(p)
        local on=p.enabled~=false
        local size=tokens.text.caption*4/3
        local height=tokens.spacing.huge+tokens.spacing.hairline
        local current=value(p.value,nil)
        local total=2*tokens.spacing.xs-tokens.spacing.hairline
        local pill={id=p.id or "segment",height=height,shrink=0,padding=tokens.spacing.xs,gap=tokens.spacing.hairline,align="center",
            radius=tokens.radii.full,fill=ui.alpha("surfaceContainerHigh",on and 1 or .4)}
        for i,o in ipairs(p.options) do
            local live=on and o.enabled~=false
            local chosen=o.selected or (current~=nil and o.id==current)
            local base=chosen and "primaryVivid" or "surfaceContainerHigh"
            local ink=chosen and "onPrimaryVivid" or (live and "onSurfaceVariant" or "onSurface")
            local width=math.ceil(ui.text_width(o.label,ui.default_font_family,size,500))+2*tokens.spacing.md+tokens.spacing.hairline
            local option_h=height-2*tokens.spacing.xs
            total=total+width+tokens.spacing.hairline
            pill[#pill+1]=kit.Button{id="option-"..i,width=width,height=option_h,padding=0,padding_top=(option_h-20)/2,shrink=0,
                radius=tokens.radii.full,selected=chosen,justify="center",align="center",
                fill=chosen and "primaryVivid" or "transparent",
                hover_fill=live and hover_tint(base) or (chosen and "primaryVivid" or "transparent"),pressed_fill=live and press_tint(base) or nil,
                aria_label=(p.aria_label or "")..": "..o.label,on_activate=live and ui.action(p.on_change,o.id) or nil,
                ui.Text{id="label",text=o.label,width=width,height=20,text_align="center",
                    font_size=size,font_weight=500,color=ui.alpha(ink,live and 1 or .4)}}
        end
        pill.width=total
        return ui.Row(pill)
    end
    -- Settings row that navigates: `title` (or `label`), optional `subtitle` (or `description`) and `icon`,
    -- a chevron at the end and a row-wide hover tint. `on_activate` is a `ui.action(...)`.
    function kit.LinkRow(p)
        local on=p.enabled~=false and p.on_activate~=nil
        local title=p.title or p.label or ""
        local subtitle=p.subtitle or p.description or ""
        local glyph_px=tokens.icons.large*4/3
        local row={id="body",width="fill",height="100%",gap=tokens.spacing.md,align="center",
            padding_left=tokens.spacing.sm,padding_right=tokens.spacing.sm}
        if p.icon then
            row[#row+1]=ui.Text{id="icon",text=p.icon,family=tokens.fonts.icon,font_size=glyph_px,width=glyph_px+2,height=24,shrink=0,color="onSurfaceVariant"}
        end
        row[#row+1]=ui.Column{id="labels",grow=1,gap=tokens.spacing.hairline,justify="center",
            ui.Text{id="label",text=title,font_size=metrics.text.body,height=20,color=on and "onSurface" or "onSurfaceVariant"},
            ui.Text{id="description",text=subtitle,visible=subtitle~="",font_size=metrics.text.caption,height=16,color="onSurfaceVariant"}}
        row[#row+1]=ui.Text{id="chevron",text="chevron_right",family=tokens.fonts.icon,font_size=glyph_px,width=glyph_px+2,height=24,shrink=0,color="onSurfaceVariant"}
        return kit.Button{id=p.id,width="fill",height=p.height or 56,shrink=0,padding=0,radius=metrics.radius.row,
            fill="transparent",hover_fill=on and ui.alpha("onSurface",.06) or "transparent",aria_label=title,
            on_activate=on and p.on_activate or nil,ui.Row(row)}
    end
    -- Keep the complete model and scroll extent; materialize viewport + one row each side.
    function kit.VirtualGrid(p)
        local columns=math.max(1,math.floor((p.width+p.gap_x)/(p.min_cell_width+p.gap_x)))
        local pitch=p.row_height+p.gap_y
        local rows=math.ceil(math.max(ui.model_count(p.model),value(p.total_count,0))/columns)
        local height=math.max(0,rows*pitch-p.gap_y)
        -- Bands of half a viewport (see kit-virtual-list): a step inside a band re-runs no Luau.
        local band=math.max(1,p.height/2)
        local start=ui.window_index(p.scroll or 0,band,0,math.max(0,height-p.height))*band
        local first=math.floor(start/pitch)
        local count=math.ceil((start+p.height+3*band)/pitch)-first
        -- `ready`: the rows that exist, so a host never steps past them.
        local shown=math.min(first+count,math.ceil(ui.model_count(p.model)/columns))
        local from=first*pitch
        local to=shown>=rows and height or math.max(from,shown*pitch-p.gap_y)
        return ui.Scroll{id=p.id,scroll=p.scroll,ready={from=from,to=to},scrollbar=p.scrollbar,grow=1,
            ui.Box{id="extent",height=height,shrink=0,width="fill",
                ui.Grid{id="window",position="absolute",top=first*pitch,width="fill",
                    columns=columns,row_height=p.row_height,gap_x=p.gap_x,gap_y=p.gap_y,
                    ui.Repeat{id="rows",model=p.model,key=p.key,first=first*columns,count=count*columns,render=p.render},
                },
            },
        }
    end
    -- Scrolling message list over the cells `bead_ui::transcript` lays out: bubble fills,
    -- text boxes (plain, Markdown blocks, code) and per-message buttons. `cells` is the
    -- windowed model, `extent` the full height, `on_action` the action fired by buttons.
    function kit.Transcript(p)
        local out=props(p,{},{cells=true,extent=true,on_action=true,action_radius=true,action_release=true})
        out[1]=ui.Box{id="extent",width=p.width,height=math.max(value(p.extent,1),1),shrink=0,
            ui.Repeat{id="cells",model=p.cells,key="id",render=function(item)
                if item.k=="fill" then
                    return ui.Box{id="fill",position="absolute",left=item.x,top=item.y,width=item.w,height=item.h,radius=item.r,fill=item.b}
                elseif item.k=="text" then
                    return ui.Text{id="text",position="absolute",left=item.x,top=item.y,width=item.w,height=item.h,text=item.t,
                        font_size=item.s,family=item.f,color=item.c}
                end
                local pad=math.floor((item.h-item.s*1.4)/2)
                return kit.Button{id="button",position="absolute",left=item.x,top=item.y,width=item.w,height=item.h,padding=0,padding_top=pad,
                    radius=p.action_radius or tokens.radii.small,activate_on_release=p.action_release,fill="surfaceContainerHigh",aria_label=item.t,on_activate=ui.action(p.on_action,item.a),
                    ui.Text{id="label",text=item.t,width=item.w,height=item.h-pad,font_size=item.s,text_align="center",color="onSurface"}}
            end}}
        return ui.Scroll(out)
    end
    -- Multi-line message box: Enter activates, Shift+Enter breaks the line.
    function kit.Composer(p)
        return kit.TextInput(props(p,{multiline=true,padding=tokens.spacing.md,radius=tokens.spacing.lg,fill="surfaceContainerHigh"}))
    end
    -- Secret input plus a show/hide button. `text` must be a mutable store named `*.secret`
    -- (kept out of traces and saved state); `revealed` is a bool, `on_toggle` flips it and
    -- `on_activate` runs on Enter. Masked fields stay out of accessibility, IME context and copy.
    -- `outlined`, `autofocus` and `on_cancel` (Escape) go to the input; outlined, the button sits inside the field's end.
    function kit.PasswordField(p)
        local shown=value(p.revealed,false)
        local out=props(p,{gap=tokens.spacing.xs,align="center",height=40},
            {text=true,revealed=true,on_toggle=true,on_activate=true,placeholder=true,show_label=true,hide_label=true,aria_label=true,
                outlined=true,autofocus=true,on_cancel=true})
        out[1]=kit.TextInput{id="field",text=p.text,placeholder=p.placeholder,masked=not shown,grow=1,aria_label=p.aria_label,
            on_activate=p.on_activate,on_cancel=p.on_cancel,autofocus=p.autofocus,outlined=p.outlined,padding_right=p.outlined and 40 or nil}
        local reveal={id="reveal",text=shown and "visibility_off" or "visibility",
            aria_label=shown and p.hide_label or p.show_label,on_activate=p.on_toggle}
        if p.outlined then
            reveal.position,reveal.right,reveal.top,reveal.width,reveal.height,reveal.fill="absolute",tokens.spacing.xs,(out.height-32)/2,32,32,"transparent"
        end
        out[2]=kit.IconButton(reveal)
        return ui.Row(out)
    end
    -- Text button for forms and prompts: centred label, `primary` fills with the primary role while
    -- armed; a nil `on_activate` dims it. `height` defaults to 36 and the button grows to share a row.
    function kit.ActionButton(p)
        local height=p.height or 36
        local armed=p.on_activate~=nil
        return kit.Button{id=p.id,height=height,grow=1,padding=0,radius=tokens.radii.full,
            fill=ui.alpha(p.primary and "primaryVivid" or "surfaceContainerHigh",armed and 1 or .4),aria_label=p.label,on_activate=p.on_activate,
            text=p.label,color=p.primary and armed and "onPrimaryVivid" or (armed and "onSurface" or "onSurfaceVariant")}
    end
    -- Row button that asks again in place: while `confirming` it shows `confirm_label` in the error
    -- colour with the same glyph and runs `on_confirm`; otherwise `label` runs `on_activate`.
    -- Rounded text/icon action; label_width is the measured advance supplied by the host.
    function kit.PillButton(p)
        local compact=p.compact==true
        local label=p.label or ""
        local size=(compact and tokens.text.caption or tokens.text.body)*4/3
        local icon=(compact and tokens.icons.small or tokens.icons.medium)*4/3
        local alpha=p.on_activate and 1 or .4
        local ink=ui.alpha(p.selected and "onPrimaryVivid" or "onSurface",alpha)
        -- Fractional-scale shaping can round the painted advance up by a pixel.
        local label_width=label~="" and math.ceil(p.label_width or #label*size*.55)+tokens.spacing.hairline or 0
        local children={}
        if p.glyph and p.glyph~="" then
            table.insert(children,ui.Text{id="icon",text=p.glyph,family=tokens.fonts.icon,font_size=icon,width=icon,height=24,color=ink})
        end
        if p.label and p.label~="" then
            table.insert(children,ui.Text{id="label",text=p.label,font_size=size,width=label_width,height=label_h(size),color=ink})
        end
        local padding=compact and tokens.spacing.xl or tokens.spacing.huge
        local text_width=label_width
        local has_icon=p.glyph and p.glyph~=""
        local extra=compact and (icon+tokens.spacing.xs+tokens.spacing.hairline) or (icon+tokens.spacing.xs+tokens.spacing.hairline/2)
        local width=padding+text_width+(has_icon and extra or 0)
        local base=p.selected and "primaryVivid" or "surfaceContainerHigh"
        local out=props(p,{width=width,height=math.max(34,size+tokens.spacing.md),padding=0,radius=tokens.radii.full,activate_on_release=true,
            fill=ui.alpha(base,alpha),hover_fill=p.on_activate and hover_tint(base) or ui.alpha(base,alpha),
            pressed_fill=p.on_activate and press_tint(base) or nil,aria_label=p.label},
            {label=true,label_width=true,glyph=true,compact=true,selected=true})
        if has_icon and label=="" then
            return kit.IconButton(props(out,{text=p.glyph,family=tokens.fonts.icon,font_size=icon,color=ink,text_align="center"}))
        end
        local gap=label~="" and has_icon and (compact and tokens.spacing.xs or tokens.spacing.sm) or 0
        local inset=math.max(0,(out.width-text_width-(has_icon and icon or 0)-gap)/2)
        out[1]=ui.Row{id="content",width=out.width,height=out.height,align="center",justify="center",padding_left=inset,
            padding_right=inset,gap=gap,table.unpack(children)}
        return kit.Button(out)
    end
    function kit.ConfirmButton(p)
        local confirming=value(p.confirming,false)
        local label=confirming and p.confirm_label or p.label
        local ink=confirming and "error" or (p.on_activate and "onSurface" or "onSurfaceVariant")
        local out=props(p,{},{label=true,confirm_label=true,glyph=true,confirming=true,on_confirm=true,on_activate=true})
        out.aria_label=label
        out.on_activate=confirming and p.on_confirm or p.on_activate
        out[1]=ui.Row{id=(p.id or "confirm").."-row",height=24,gap=tokens.spacing.md,align="center",
            p.glyph and ui.Text{id="glyph",text=p.glyph,width=24,height=24,shrink=0,family=tokens.fonts.icon,font_size=tokens.icons.large*4/3,color=ink} or nil,
            ui.Text{id="label",text=label,height=label_h(tokens.text.body*4/3),grow=1,font_size=tokens.text.body*4/3,color=ink}}
        return kit.Button(out)
    end
    function kit.List(p) return ui.Scroll(props(p,{grow=1})) end
    function kit.ListRow(p) return kit.Button(props(p,{height=40,width="fill",text_align="left"})) end
    -- A graph canvas (spec 0232). `graph=ui.graph(nodes, edges)` hands `{{id,label?,weight?,group?}}` and
    -- `{{from,to}}` to Rust once (from a module, so the tables can go); Rust reconciles by id and owns
    -- layout, hit testing, pan, zoom, hover, selection, keyboard focus and labels. `on_hover` gets the
    -- node id ("" when nothing is hovered), `on_select` the clicked node's id ("" when Escape clears) and
    -- `on_activate` the double-clicked or Enter-activated node's id. `highlight` lists node ids (or binds a
    -- list store of `{id}` records) drawn at full strength while the rest dims. `style.groups` lists one
    -- colour (palette role) per node `group` (integer N uses entry (N-1) % #groups + 1, so it wraps; 0 or no group uses `node`).
    -- The camera frames all nodes on first data; bump `fit` (a number) to re-frame on demand. `style` holds palette
    -- roles (`node`, `edge`, `hover`, `selected`, `focus`, `label`) and numbers (`node_radius`,
    -- `label_size`, `label_zoom`, `max_labels`, `lod_zoom`, `far_edge_alpha`).
    function kit.GraphCanvas(p) return ui.Graph(props(p,{width="fill",height="fill",fill="surface",radius=tokens.radii.small})) end
    function kit.Card(p) return ui.Column(props(p,{padding=tokens.spacing.md,gap=tokens.spacing.sm,radius=tokens.radii.medium,fill="surfaceContainer"})) end
    -- The form field look (B0488): surface fill, a 1 px outline border and 12 px sides.
    local FIELD=table.freeze{fill="surface",border_width=1,border_color="outline",padding_left=tokens.spacing.md,padding_right=tokens.spacing.md}
    -- `outlined` takes the form field look, with a 2 px primary border while focused.
    function kit.TextInput(p)
        local base={height=40,padding=tokens.spacing.sm,radius=tokens.radii.small,font_size=tokens.text.body*4/3}
        if p.outlined then base=props(FIELD,base) base.focus_border_width=2 end
        return ui.TextInput(props(p,base,{outlined=true}))
    end
    function kit.Pill(p) return ui.Row(p) end
    -- Count badge (spec 0264): a 15 px pill anchored to the top-right corner of its parent, an icon box
    -- with a size. `tone` is the fill role; the ink is its on-colour, or the surface colour for host
    -- roles without one (attention colours contrast with the surface by design). `fill`/`color`
    -- override, `top`/`right` move the anchor. Hidden when `text` is empty or "0".
    local badge_ink={primary="onPrimary",secondary="onSecondary",tertiary="onTertiary",error="onError"}
    function kit.Badge(p)
        local text=tostring(value(p.text,"") or "")
        local tone=p.tone or "primary"
        -- Whole-pixel width: a box sized to a fractional advance can wrap its last glyph.
        return ui.Text(props(p,{position="absolute",top=-5,right=-7,height=15,radius=7.5,padding=0,
            width=math.max(15,math.ceil(ui.text_width(text,p.family or ui.default_font_family,10,600))+8),
            text=text,text_align="center",font_size=10,font_weight=600,fill=tone,
            color=badge_ink[tone] or "surface",visible=text~="" and text~="0"},{tone=true,text=true}))
    end
    -- Filter chip (spec 0274): a 36 px pill, optional leading `icon`, `on` fills `primaryContainer`.
    function kit.Chip(p)
        local text=tostring(value(p.text,"") or "")
        local on=value(p.on,false)
        local ink=on and "onPrimaryVivid" or "onSurface"
        local base=on and "primaryVivid" or "surfaceContainerHigh"
        local glyph_px=tokens.icons.large*4/3
        local label_w=math.ceil(ui.text_width(text,ui.default_font_family,metrics.text.label,500))+tokens.spacing.hairline
        local pad=tokens.spacing.lg
        local kids={}
        if p.icon then
            kids[#kids+1]=ui.Text{id="icon",text=p.icon,family=tokens.fonts.icon,font_size=glyph_px,width=glyph_px+2,height=24,shrink=0,
                color=on and "onPrimaryVivid" or "onSurfaceVariant"}
        end
        kids[#kids+1]=ui.Text{id="label",text=text,width=label_w,height=label_h(metrics.text.label),shrink=0,font_size=metrics.text.label,font_weight=500,color=ink}
        local width=2*pad+label_w+(p.icon and glyph_px+2+tokens.spacing.sm or 0)
        return kit.Button(props(p,{width=width,height=36,padding=0,radius=metrics.radius.chip,shrink=0,fill=base,hover_fill=hover_tint(base),pressed_fill=press_tint(base),
            aria_label=text,
            ui.Row{id="content",width=width,height=36,align="center",justify="center",gap=tokens.spacing.sm,table.unpack(kids)}},
            {text=true,icon=true,on=true}))
    end
    -- Small mono tag (spec 0274): 11 px mono text in an `outline` border, radius 6.
    function kit.Tag(p)
        local text=tostring(value(p.text,"") or "")
        local mono=tokens.fonts.mono
        local width=math.ceil(ui.text_width(text,mono,11))+2*tokens.spacing.sm+2
        return ui.Row(props(p,{width=width,height=20,shrink=0,align="center",justify="center",radius=6,border_width=1,border_color="outline",
            ui.Text{id="label",text=text,family=mono,font_size=11,width=width-2,height=16,text_align="center",color="onSurfaceVariant"}},
            {text=true}))
    end
    -- Empty state (spec 0276): centred in `width` x `height` (absolute at `left`/`top` when given): hero outline
    -- glyph, `title`, optional `detail` caption and at most one `chip` pill (`chip_glyph`, `on_chip`).
    function kit.EmptyState(p)
        local glyph_px=tokens.icons.hero*4/3
        local col={id=p.id or "empty",width=p.width,height=p.height,gap=tokens.spacing.sm,align="center",justify="center",
            ui.Text{id="glyph",text=p.glyph,family=tokens.fonts.icon,font_size=glyph_px,width=glyph_px,height=glyph_px,text_align="center",color="outline"},
            ui.Text{id="title",text=p.title,width=p.width,height=22,font_size=metrics.text.body,font_weight=500,text_align="center",color="onSurface"}}
        if p.left~=nil or p.top~=nil then col.position,col.left,col.top="absolute",p.left or 0,p.top or 0 end
        if p.detail and p.detail~="" then
            col[#col+1]=ui.Text{id="detail",text=p.detail,width=p.width,height=18,font_size=metrics.text.caption,text_align="center",color="onSurfaceVariant"}
        end
        if p.chip then col[#col+1]=kit.Chip{id="chip",text=p.chip,icon=p.chip_glyph,on=false,on_activate=p.on_chip} end
        return ui.Column(col)
    end
    -- Notification row (spec 0276): 72 px, icon tile (`icon` is a host icon name; a bell glyph when empty),
    -- `caption` line, 600-weight `title`, one `body` line and a dismiss button (`on_dismiss`; nil disables it).
    function kit.NoticeRow(p)
        local tile,px=28,tokens.icons.medium*4/3
        local text_w=math.max(0,p.width-tokens.spacing.md*2-tile*2-tokens.spacing.compact*2)
        local row_id=p.id and "notice-"..p.id or "notice"
        return ui.Row{id=row_id,width=p.width,height=72,shrink=0,radius=tokens.radii.medium,fill=p.fill or "surfaceContainer",
            padding_left=tokens.spacing.md,padding_right=tokens.spacing.md,gap=tokens.spacing.compact,align="center",
            ui.Box{id="icon-tile",width=tile,height=tile,radius=tokens.radii.small,fill="surfaceContainerHighest",shrink=0,padding=(tile-px)/2,
                p.icon and p.icon~="" and ui.Image{id="icon",icon=p.icon,width=px,height=px,aria_label=p.caption}
                    or ui.Text{id="icon",text="notifications",family=tokens.fonts.icon,font_size=px,width=px,height=px,text_align="center",color="onSurfaceVariant"}},
            ui.Column{id="text",width=text_w,gap=0,
                ui.Text{id="caption",text=p.caption or "",width=text_w,height=16,font_size=metrics.text.caption,color="onSurfaceVariant"},
                ui.Text{id="title",text=p.title or "",width=text_w,height=20,font_size=metrics.text.body,font_weight=600,color="onSurface"},
                ui.Text{id="body",text=p.body or "",width=text_w,height=16,font_size=metrics.text.caption,color="onSurfaceVariant"}},
            -- Shown while the row holds the pointer or keyboard focus (spec 0280).
            kit.IconButton{id="dismiss",text="close",aria_label=p.dismiss_label or "Dismiss",width=tile,height=tile,padding=0,radius=tokens.radii.full,shrink=0,visible_on_hover=row_id,
                font_size=px,fill="transparent",hover_fill="surfaceContainerHighest",color="onSurfaceVariant",on_activate=p.on_dismiss}}
    end
    function kit.Bar(p)
        local e=edge(p);local vertical=e=="left" or e=="right"
        return (vertical and ui.Column or ui.Row)(props(p,{width=vertical and 50 or "100%",height=vertical and "100%" or 50,
            align="center",direction=e=="bottom" and "row-reverse" or e=="right" and "column-reverse" or vertical and "column" or "row"}))
    end
    function kit.Panel(p)
        -- B0541: the checked edge, so an unset one is "top" like ui.Panel's (it was "left").
        return ui.Panel(props(p,{edge=edge(p),open=true,radius=tokens.radii.medium,fill="surface",gap=tokens.spacing.sm}))
    end
    function kit.Popover(p)
        local e=edge(p);local out=props(p,{position="absolute",width=240,padding=tokens.spacing.md,
            radius=tokens.radii.medium,fill="surfaceContainerHigh"},{bar_size=true})
        local distance=(p.bar_size or 50)+tokens.spacing.sm
        if e=="top" then out.top=distance elseif e=="bottom" then out.bottom=distance
        elseif e=="left" then out.left=distance else out.right=distance end
        return ui.Column(out)
    end
    -- Compact host supplied group badge for a bar. Its menu is a separate surface because
    -- bar slots may clip children; render CollectionSwitcherMenu in the host's popout.
    -- `groups` is an ordered array of `{id,label}`. Buttons use normal keyboard activation.
    function kit.CollectionSwitcher(p)
        local groups=value(p.groups,{})
        if #groups<=1 then return ui.Box{id=p.id,width=0,height=0} end
        local current_id=value(p.current,nil)
        local current,index
        for i,group in ipairs(groups) do if group.id==current_id then current,index=group,i;break end end
        current,index=current or groups[1],index or 1
        return kit.Button{id=p.id,height=p.height or 32,padding=0,padding_left=tokens.spacing.sm,padding_right=tokens.spacing.sm,
            width=p.width or 112,text=current.label or tostring(index),selected=true,
            aria_label=p.switcher_label or current.label or tostring(index),
            on_activate=p.on_toggle and ui.action(p.on_toggle) or nil}
    end
    -- Every row is the kit's 40 px control height, so labels fit at the body text size.
    local function collection_rows(p)
        local groups=value(p.groups,{})
        local current_id=value(p.current,nil)
        local rows={}
        for i,group in ipairs(groups) do
            local label=group.label or tostring(i)
            rows[#rows+1]=kit.ListRow{id="group-"..tostring(group.id),text=label,selected=group.id==current_id,
                aria_label=label,on_activate=p.on_switch and ui.action(p.on_switch,group.id) or nil}
            if p.on_rename then rows[#rows+1]=kit.Button{id="rename-"..tostring(group.id),
                text=p.rename_label or "Rename",aria_label=(p.rename_label or "Rename").." "..label,
                on_activate=ui.action(p.on_rename,group.id)} end
        end
        if p.editing and p.editing.value then
            rows[#rows+1]=kit.TextInput{id="group-name",text=ui.bind(p.editing.value),placeholder=p.editing.label,
                aria_label=p.editing.label,on_activate=ui.action(p.on_commit)}
            rows[#rows+1]=ui.Row{id="editor-actions",width="fill",height=40,shrink=0,gap=tokens.spacing.xs,align="center",justify="end",
                kit.Button{id="save-name",width=88,shrink=0,text=p.save_label or "Save",on_activate=ui.action(p.on_commit)},
                kit.Button{id="cancel-name",width=88,shrink=0,text=p.cancel_label or "Cancel",on_activate=ui.action(p.on_cancel)}}
        elseif p.on_create then rows[#rows+1]=kit.Button{id="create",text=p.create_label or "Create",
            on_activate=ui.action(p.on_create)} end
        for _,action in ipairs(p.actions or {}) do
            rows[#rows+1]=kit.Button{id="host-"..tostring(action.id),text=action.label,
                aria_label=action.label,on_activate=ui.action(action.action,action.arg)}
        end
        return rows
    end
    -- Generic menu body intended for the host's popout surface. Hosts own any app-specific
    -- state and can show an editor by setting `editing={value=<store key>,label=<text>}`.
    -- Supply a bounded `height` and bound `scroll` value to keep long group lists usable.
    function kit.CollectionSwitcherMenu(p)
        local menu={id=p.id,width=p.width or 240,height=p.height,gap=tokens.spacing.xs,scroll=p.scroll}
        for _,row in ipairs(collection_rows(p)) do table.insert(menu,row) end
        if p.height then return ui.Scroll(menu) end
        return ui.Column(menu)
    end
    -- The menu's natural content height for the same props, so a host can size its popout.
    function kit.CollectionSwitcherMenuHeight(p)
        local n=#collection_rows(p)
        return n*40+math.max(n-1,0)*tokens.spacing.xs
    end
    kit.Peek=kit.Popover
    function kit.Tooltip(p) return kit.Popover(props(p,{width=180,padding=tokens.spacing.sm})) end
    function kit.LevelMeter(p)
        local level=math.clamp(value(p.value,0),0,1)
        return ui.Box{id=p.id,width=p.width or 160,height=p.height or 8,radius=tokens.radii.full,fill=p.track or "surfaceContainerHigh",aria_label=p.label,
            ui.Box{id="level",width=(level*100).."%",height="100%",radius=tokens.radii.full,fill=p.ink or "primaryVivid"}}
    end
    -- Form kit (B0045). Generic rows over plain data; callers pass labels, values and
    -- ready-made actions, so no product or setting id lives here. Sizes and colours are tokens.
    local sp,tx=tokens.spacing,tokens.text
    local function maybe(action,enabled) if enabled then return action end return nil end
    -- Lines `text` takes at `size` in `width` px, counted by the renderer's own wrap (B0591d): a word wider than the
    -- room spreads over lines. Without a numeric width the row's width is unknown to Luau and the text stays one line.
    local function wrapped_lines(text,size,width)
        if type(width)~="number" or width<=0 or text=="" then return 1 end
        return ui.text_lines(text,ui.default_font_family,size,width)
    end
    -- A label too wide for its column ends in "…" on one line instead of wrapping into a clipped second (B0617): the
    -- longest prefix that fits the same 0.98 margin the wrap count uses, found by binary search over characters.
    local function ellipsize(text,size,width)
        if type(text)~="string" or type(width)~="number" or width<=0 or text=="" then return text end
        local family,room=ui.default_font_family,width*0.98
        if ui.text_width(text,family,size)<=room then return text end
        local function cut(k) return string.gsub(string.sub(text,1,(utf8.offset(text,k+1) or #text+1)-1),"%s+$","").."…" end
        local lo,hi=0,(utf8.len(text) or #text)-1
        while lo<hi do
            local mid=math.floor((lo+hi+1)/2)
            if ui.text_width(cut(mid),family,size)<=room then lo=mid else hi=mid-1 end
        end
        return cut(lo)
    end
    -- A description's height: one line keeps 16 px, `n` lines are laid `size*1.4` apart as painted, rounded up so the box is never shorter than its lines (B0591b, B0591f).
    local function lines_height(n) return n==1 and 16 or math.ceil(n*tx.caption*4/3*1.4) end
    -- Pass the row's pixel `width` for a long text to wrap and the row to grow (B0591); a single line is unchanged.
    function kit.HelpText(p)
        local size=tx.caption*4/3
        local n=wrapped_lines(p.text or "",size,p.width)
        return ui.Text{id=p.id,text=p.text,width=p.width or "fill",height=lines_height(n)+4,shrink=0,font_size=size,color="onSurfaceVariant"}
    end
    -- The width a FormRow control takes: its own number, or a Row's children plus gaps and padding (one level).
    -- nil when any is not a number (e.g. "fill").
    local function extent(v)
        local pr=v.props
        if type(pr.width)=="number" then return pr.width end
        if v.kind~="row" then return nil end
        local total,count=(pr.padding_left or pr.padding or 0)+(pr.padding_right or pr.padding or 0),0
        for _,c in v.children do
            if type(c.props.width)~="number" then return nil end
            total+=c.props.width;count+=1
        end
        return total+math.max(count-1,0)*(pr.gap or 0)
    end
    function kit.Swatch(p)
        return ui.Box{id=p.id,width=p.size or 24,height=p.size or 24,radius=tokens.radii.small,fill=p.color,
            border_width=1,border_color="outlineVariant",aria_label=p.label}
    end
    -- Label and description on the left, the control children on the right.
    function kit.FormRow(p)
        local on=p.enabled~=false
        local out=props(p,{width="fill",height=p.height or 56,shrink=0,gap=sp.md,align="center",padding_left=sp.sm,padding_right=sp.sm,
            radius=tokens.radii.small},{label=true,description=true,enabled=true,height=true})
        -- B0591: with a numeric `width`, a description too long for what the controls leave wraps and the row grows
        -- by its extra lines. B0591b: the controls' widths are taken off (B0591e: each with its gap, as the labels column is the row minus the controls and one gap per control), and under 128 px the description goes
        -- under the controls at the row's inner width. An unknown control width keeps one line.
        local n,under,room=1,false,nil
        local inner=type(p.width)=="number" and p.width-2*sp.sm
        if inner then
            room=inner
            for k,v in p do
                if type(k)=="number" and type(v)=="table" and room then
                    local w=extent(v)
                    room=w and room-w-sp.md
                end
            end
            under=room~=nil and room<128 and (p.description or "")~=""
            n=wrapped_lines(p.description or "",tx.caption*4/3,under and inner or room)
        end
        local height=p.height or 56
        local desc=ui.Text{id="description",text=p.description or "",visible=(p.description or "")~="",font_size=tx.caption*4/3,height=lines_height(n),color="onSurfaceVariant"}
        -- A row with no label and no description beside it (none, or under the controls, B0627b) has no labels column
        -- (and no gap before its first control).
        local bare=(p.label or "")=="" and ((p.description or "")=="" or under)
        local labels=not bare and ui.Column{id="labels",grow=1,gap=sp.hairline,justify="center",
            ui.Text{id="label",text=ellipsize(p.label,tx.body*4/3,room),font_size=tx.body*4/3,height=20,color=on and "onSurface" or "onSurfaceVariant"},
            not under and desc or nil} or nil
        out.height=height+lines_height(n)-(under and 0 or 16)
        local row=under and {id="inner",width="fill",height=height,gap=sp.md,align="center"} or {}
        row[1]=labels
        -- B0541: children keep their slots (a nil one is a hole ui.Row skips), so a nil does not end the copy.
        for k,v in out do
            if type(k)=="number" then row[k+1]=v elseif not under then row[k]=v end
        end
        -- Its controls stay at the end, where the grown labels column put them (B0627b).
        if bare and row.justify==nil then row.justify="end" end
        if not under then return ui.Row(row) end
        local col={}
        for k,v in out do if type(k)~="number" then col[k]=v end end
        col.gap=0;col.align="start"
        col[1]=ui.Row(row);col[2]=desc
        return ui.Column(col)
    end
    function kit.ToggleRow(p)
        -- The switch reads as the label and its state, in Switch's words (B0630a).
        local state=value(p.checked,false) and "On" or "Off"
        return kit.FormRow{id=p.id,width=p.width,label=p.label,description=p.description,enabled=p.enabled,
            kit.Switch{id="switch",checked=p.checked,aria_label=p.label and p.label..", "..state or state,on_activate=maybe(p.on_activate,p.enabled~=false)}}
    end
    function kit.ChoiceRow(p)
        local on=p.enabled~=false
        local buttons={}
        for i,o in ipairs(p.options) do
            buttons[i]=kit.Button{id="option-"..i,text=o.label,height=32,padding=sp.xs,padding_left=sp.sm,padding_right=sp.sm,shrink=0,text_align="center",
                width=sp.xxl+(utf8.len(o.label) or 4)*8,selected=o.selected,
                fill=o.selected and "primaryContainer" or "surfaceContainer",color=o.selected and "onPrimaryContainer" or "onSurface",
                hover_fill=o.selected and hover_tint("primaryContainer") or nil,aria_label=p.label..": "..o.label,on_activate=maybe(ui.action(p.on_change,o.id),on and o.enabled~=false)}
        end
        buttons.id="options";buttons.gap=sp.xs
        return kit.FormRow{id=p.id,width=p.width,label=p.label,description=p.description,enabled=p.enabled,ui.Row(buttons)}
    end
    function kit.NumberRow(p)
        local on=p.enabled~=false
        return kit.FormRow{id=p.id,width=p.width,label=p.label,description=p.description,enabled=p.enabled,
            kit.IconButton{id="decrease",text="remove",aria_label=p.label.." -",on_activate=maybe(p.on_decrease,on and not p.at_min)},
            ui.Text{id="value",text=p.text..(p.unit or ""),width=64,height=24,text_align="center",font_size=tx.body*4/3,color="onSurface"},
            kit.IconButton{id="increase",text="add",aria_label=p.label.." +",on_activate=maybe(p.on_increase,on and not p.at_max)}}
    end
    -- The value in an outlined field; editing swaps in the text input in the same box (focused on mount, Escape
    -- runs `on_cancel`) with save and cancel inside its end, so nothing moves.
    function kit.TextRow(p)
        local on=p.enabled~=false
        local children={}
        if p.swatch then table.insert(children,kit.Swatch{id="swatch",color=p.swatch,label=p.label}) end
        if p.editing then
            local icon={position="absolute",top=sp.xs,width=32,height=32,fill="transparent"}
            table.insert(children,ui.Box{width=240,height=40,shrink=0,
                kit.TextInput{id="field",text=p.field,width=240,outlined=true,padding_right=32*2+sp.xs*3,aria_label=p.label,
                    autofocus=true,on_cancel=p.on_cancel},
                kit.IconButton(props(icon,{id="save",text="check",right=32+sp.xs*2,aria_label=p.save_label,on_activate=p.on_save})),
                kit.IconButton(props(icon,{id="cancel",text="close",right=sp.xs,aria_label=p.cancel_label,on_activate=p.on_cancel}))})
        else
            table.insert(children,kit.Button(props(FIELD,{id="edit",text=p.text,width=240,height=40,padding=sp.sm,press_scale=1,
                hover_fill=hover_tint("surface"),aria_label=p.label..": "..p.text,on_activate=maybe(p.on_edit,on)})))
        end
        return kit.FormRow{id=p.id,width=p.width,label=p.label,description=p.description,enabled=p.enabled,table.unpack(children)}
    end
    -- N rows of (index, short field, long field), 40 px high (B0490): `rows` is `{index,short,long}`; an empty
    -- cell shows its muted placeholder. A click sends `on_edit` (an action name) the argument "<row>:<column>"
    -- (column "short" or "long"); `editing` is `{row=i,column=...}` and that cell becomes the outlined input in the
    -- same box (Enter runs `on_save`, Escape `on_cancel`). `short_family` is the short column's font (e.g. icons).
    function kit.TableEditor(p)
        local on=p.enabled~=false
        local label=p.label or ""
        local ed=p.editing
        local rows={id=p.id,width="fill",shrink=0}
        for i,row in ipairs(p.rows) do
            local cells={id="row-"..i,width="fill",height=40,gap=10,align="center",
                ui.Text{id="index",text=row.index,width=22,shrink=0,text_align="center",font_size=tx.caption*4/3,color="onSurfaceVariant"}}
            for _,c in ipairs{{"short",64,row.short,p.short_placeholder or "—","symbol",p.short_family},
                    {"long","fill",row.long,p.long_placeholder or "Name","name"}} do
                local col,width,text,hint,noun,family=table.unpack(c)
                local shown=(text or "")~=""
                local name=label.." "..row.index.." "..noun
                -- The fill cell also shrinks, so it ends with its row (B0630a).
                local grow=width=="fill" and 1 or nil
                if ed and ed.row==i and ed.column==col then
                    cells[#cells+1]=kit.TextInput{id=col,text=p.field,width=width,grow=grow,shrink=grow,height=34,outlined=true,autofocus=true,
                        on_activate=p.on_save,on_cancel=p.on_cancel,aria_label=name}
                else
                    -- 6 px above and below leave a 22 px box, so descenders show (B0630a).
                    cells[#cells+1]=kit.Button(props(FIELD,{id=col,text=shown and text or hint,width=width,grow=grow,shrink=grow,height=34,
                        padding=6,press_scale=1,family=shown and family or nil,hover_fill=hover_tint("surface"),
                        color=(shown and on) and "onSurface" or "onSurfaceVariant",aria_label=name,
                        on_activate=maybe(ui.action(p.on_edit,i..":"..col),on)}))
                end
            end
            rows[i]=ui.Row(cells)
        end
        return ui.Column(rows)
    end
    function kit.ListEditor(p)
        local on=p.enabled~=false
        local rows={}
        for i,item in ipairs(p.items) do
            local buttons={id="buttons",gap=sp.xs,align="center"}
            if p.reorder then
                local last=#p.items
                buttons[#buttons+1]=kit.IconButton{id="up",text="arrow_upward",aria_label=item.label.." "..(p.up_label or "up"),
                    on_activate=maybe(ui.action(p.on_remove,(p.remove_prefix or "")..(item.up or "")),on and i>1)}
                buttons[#buttons+1]=kit.IconButton{id="down",text="arrow_downward",aria_label=item.label.." "..(p.down_label or "down"),
                    on_activate=maybe(ui.action(p.on_remove,(p.remove_prefix or "")..(item.down or "")),on and i<last)}
            end
            buttons[#buttons+1]=kit.IconButton{id="remove",text="close",aria_label=(p.remove_label or "Remove").." "..item.label,on_activate=maybe(ui.action(p.on_remove,(p.remove_prefix or "")..item.id),on)}
            rows[i]=kit.FormRow{id="item-"..i,label=item.label,description="",height=40,enabled=on,ui.Row(buttons)}
        end
        rows.id="items";rows.width="fill";rows.gap=sp.xs;rows.shrink=0
        local add
        if p.editing then
            add=ui.Row{id="add",width="fill",gap=sp.sm,align="center",
                kit.TextInput{id="field",text=p.field,grow=1,outlined=true,autofocus=true,on_cancel=p.on_cancel,aria_label=p.label},
                kit.IconButton{id="save",text="check",aria_label=p.save_label,on_activate=p.on_save},
                kit.IconButton{id="cancel",text="close",aria_label=p.cancel_label,on_activate=p.on_cancel}}
        else
            add=kit.PillButton{id="add",glyph="add",label=p.add_label,on_activate=maybe(p.on_edit,on)}
        end
        return ui.Column{id=p.id,width="fill",shrink=0,gap=sp.xs,padding=sp.sm,
            ui.Text{id="label",text=p.label,height=20,font_size=tx.body*4/3,color=on and "onSurface" or "onSurfaceVariant"},
            ui.Column(rows),add}
    end
    -- Label and value on one line (a read-only fact, a history entry): `description` goes under the label.
    function kit.InfoRow(p)
        return kit.FormRow{id=p.id,width=p.width,label=p.label,description=p.description,enabled=true,
            ui.Text{id="value",text=p.value or "",visible=(p.value or "")~="",width=math.min(360,8+9*(utf8.len(p.value or "") or 0)),shrink=0,
                height=24,font_size=tx.body*4/3,text_align="right",color="onSurfaceVariant"}}
    end
    -- Options too many for one line: label and description above, the options as wrapping chips below.
    -- `items`: `{id,label,selected,enabled}`; a click sends `on_change` with the item id.
    -- The items split into lines: at most `per_row` each and, given a numeric `width`, no wider than it (6 px gaps);
    -- a chip wider than `width` still gets a line of its own.
    local function chip_lines(items,per_row,width)
        local lines,line,used={},nil,0
        for _,item in ipairs(items) do
            local w=item.width or 2*sp.md+8+(utf8.len(item.label) or 4)*9
            if not line or #line>=per_row or (width and used+6+w>width) then line={};used=-6;table.insert(lines,line) end
            table.insert(line,item);used+=6+w
        end
        return lines
    end
    function kit.ChipsRow(p)
        local per_row=p.per_row or 4
        local width=type(p.width)=="number" and p.width-2*sp.sm or nil
        local lines=math.max(1,#chip_lines(p.items,per_row,width))
        -- A row without label (and description) is just its chips.
        local titled=(p.label or "")~=""
        local described=(p.description or "")~=""
        local n=wrapped_lines(p.description or "",tx.caption*4/3,width)
        -- Only the parts present take height and a gap: the space under the last chip line is the padding.
        return ui.Column{id=p.id,width=p.width or "fill",shrink=0,gap=sp.xs,padding=sp.sm,
            height=sp.sm*2+(titled and 20+sp.xs or 0)+(described and lines_height(n)+sp.xs or 0)+lines*38-6,
            titled and ui.Text{id="label",text=p.label,height=20,font_size=tx.body*4/3,color=p.enabled~=false and "onSurface" or "onSurfaceVariant"} or nil,
            described and ui.Text{id="description",text=p.description,height=lines_height(n),font_size=tx.caption*4/3,color="onSurfaceVariant"} or nil,
            kit.ChipRow{id="chips",items=p.items,per_row=per_row,width=width,on_change=p.on_change}}
    end
    -- A device or entity line: icon, title and detail on the left, buttons on the right, and an optional
    -- slider line below (`slider`: `{value,min,max,step,label,prefix,text,enabled}`; the new value goes to
    -- `on_action` as `prefix..value`). `buttons`: `{id,label,icon,selected,enabled}`; `id` is the argument.
    -- `busy` shows a busy ring in place of the buttons; `error` is a line in the error colour under the detail.
    function kit.DeviceRow(p)
        local on=p.enabled~=false
        local buttons={id="buttons",gap=sp.xs,align="center"}
        for i,b in ipairs(p.buttons or {}) do
            local armed=on and b.enabled~=false
            local action=maybe(ui.action(p.on_action,b.id),armed)
            if b.icon then
                buttons[#buttons+1]=kit.IconButton{id="button-"..i,text=b.icon,selected=b.selected,aria_label=b.label,on_activate=action,
                    fill=b.selected and "primaryContainer" or "surfaceContainer",color=b.selected and "onPrimaryContainer" or "onSurface",
                    hover_fill=b.selected and hover_tint("primaryContainer") or nil}
            else
                buttons[#buttons+1]=kit.Button{id="button-"..i,text=b.label,height=32,padding=sp.xs,padding_left=sp.sm,padding_right=sp.sm,shrink=0,text_align="center",
                    width=sp.xxl+(utf8.len(b.label) or 4)*8,selected=b.selected,
                    fill=b.selected and "primaryContainer" or "surfaceContainer",color=b.selected and "onPrimaryContainer" or "onSurface",
                    hover_fill=b.selected and hover_tint("primaryContainer") or nil,aria_label=p.title..": "..b.label,on_activate=action}
            end
        end
        local err=(p.error or "")~=""
        local head={id=p.slider and "head" or p.id,width="fill",height=err and 74 or 56,shrink=0,gap=sp.md,align="center",padding_left=sp.sm,
            padding_right=sp.sm,radius=tokens.radii.small}
        if p.icon then
            head[#head+1]=ui.Text{id="icon",text=p.icon,width=24,height=24,shrink=0,family=tokens.fonts.icon,font_size=tokens.icons.large*4/3,color="onSurfaceVariant"}
        end
        head[#head+1]=ui.Column{id="labels",grow=1,gap=sp.hairline,justify="center",
            ui.Text{id="label",text=p.title,font_size=tx.body*4/3,height=20,color=on and "onSurface" or "onSurfaceVariant"},
            ui.Text{id="description",text=p.detail or "",visible=(p.detail or "")~="",font_size=tx.caption*4/3,height=16,color="onSurfaceVariant"},
            err and ui.Text{id="error",text=p.error,font_size=tx.caption*4/3,height=16,color="error"} or nil}
        -- shortcut: the ring does not turn (an Arc angle marker relayouts every frame); animate it if Arc angles patch.
        head[#head+1]=p.busy and ui.Box{id="busy",width=24,height=24,shrink=0,
            ui.Arc{id="track",position="absolute",left=3,top=3,width=18,height=18,start_angle=0,sweep_angle=360,stroke_width=2,color="outlineVariant"},
            ui.Arc{id="head",position="absolute",left=3,top=3,width=18,height=18,start_angle=-90,sweep_angle=90,stroke_width=2,color="primary"}}
            or ui.Row(buttons)
        head=ui.Row(head)
        if not p.slider then return head end
        local s=p.slider
        return ui.Column{id=p.id,width="fill",shrink=0,gap=0,head,
            ui.Row{id="level",width="fill",height=36,shrink=0,gap=sp.md,align="center",padding_left=sp.sm,padding_right=sp.sm,
                s.enabled and kit.Slider{id="slider",value=s.value,min=s.min,max=s.max,step=s.step,width=320,label=s.label,
                    on_change=p.on_action,change_arg=function(n) return s.prefix..n end} or kit.LevelMeter{id="slider",
                    value=s.max~=s.min and (s.value-s.min)/(s.max-s.min) or 0,width=320},
                ui.Text{id="percent",text=s.text,width=48,height=24,font_size=tx.caption*4/3,text_align="right",color="onSurface"}}}
    end
    -- A searchable pick list: a filter field (`field` store), the matching entries and a count of the rest.
    -- `items`: `{id,label,selected}`; a click sends `on_pick` with the item id.
    function kit.PickerList(p)
        local on=p.enabled~=false
        local rows={id="entries",width="fill",gap=sp.hairline,shrink=0}
        for i,item in ipairs(p.items) do
            rows[#rows+1]=kit.Button{id="entry-"..i,text=item.label,height=36,width="fill",text_align="left",padding_left=sp.md,
                selected=item.selected,fill=item.selected and "primaryContainer" or "surfaceContainer",
                hover_fill=item.selected and hover_tint("primaryContainer") or nil,
                color=item.selected and "onPrimaryContainer" or "onSurface",aria_label=item.label,
                on_activate=maybe(ui.action(p.on_pick,item.id),on)}
        end
        if #p.items==0 and p.empty then
            rows[#rows+1]=ui.Text{id="empty",text=p.empty,height=20,font_size=tx.caption*4/3,color="onSurfaceVariant"}
        end
        if (p.more or "")~="" then
            rows[#rows+1]=ui.Text{id="more",text=p.more,height=16,font_size=tx.caption*4/3,color="onSurfaceVariant"}
        end
        return ui.Column{id=p.id,width="fill",shrink=0,gap=sp.xs,padding=sp.sm,
            ui.Text{id="label",text=p.label,height=20,font_size=tx.body*4/3,color=on and "onSurface" or "onSurfaceVariant"},
            kit.TextInput{id="filter",text=p.field,placeholder=p.placeholder,width="fill",aria_label=p.placeholder},
            ui.Column(rows)}
    end
    -- Ask for a secret in a form: label, the outlined masked field (`field` is a `*.secret` store; focused on mount,
    -- Escape runs `on_cancel`), two buttons and an optional `hint` line under the row.
    function kit.SecretRow(p)
        local on=p.enabled~=false
        local hint=(p.hint or "")~=""
        local row=kit.FormRow{id=hint and "row" or p.id,label=p.label,description="",enabled=on,height=56,
            kit.PasswordField{id="password",text=p.field,revealed=p.revealed,on_toggle=p.on_toggle,on_activate=maybe(p.on_join,on),width=240,
                placeholder=p.label,show_label=p.show_label,hide_label=p.hide_label,aria_label=p.label,
                outlined=true,autofocus=true,on_cancel=p.on_cancel},
            kit.Button{id="join",text=p.join_label,width=88,height=32,padding=sp.xs,text_align="center",fill="primaryContainer",color="onPrimaryContainer",on_activate=maybe(p.on_join,on)},
            kit.Button{id="cancel",text=p.cancel_label,width=88,height=32,padding=sp.xs,text_align="center",on_activate=p.on_cancel}}
        if not hint then return row end
        return ui.Column{id=p.id,width="fill",shrink=0,row,
            ui.Text{id="hint",text=p.hint,width="fill",height=16,padding_left=sp.sm,font_size=tx.caption*4/3,color="onSurfaceVariant"}}
    end
    -- A choice that needs an explicit apply: shows what is pending and offers both ways out. The buttons keep
    -- their width (`shrink=0`); the sentence takes what is left and clips.
    function kit.ApplyBar(p)
        local function button(id,label,action,primary)
            return kit.Button{id=id,text=label,width=96,height=32,shrink=0,padding=sp.xs,radius=tokens.radii.full,text_align="center",
                fill=primary and "primaryVivid" or "surfaceContainerHigh",color=primary and "onPrimaryVivid" or "onSurface",
                aria_label=label,on_activate=action}
        end
        return ui.Row{id=p.id,width="fill",height=40,shrink=0,gap=sp.sm,align="center",padding_left=sp.sm,padding_right=sp.sm,
            radius=tokens.radii.small,fill="secondaryContainer",
            ui.Text{id="pending",text=p.text,grow=1,shrink=1,height=20,font_size=tx.caption*4/3,color="onSecondaryContainer"},
            button("apply",p.apply_label,p.on_apply,true),button("discard",p.discard_label,p.on_discard,false)}
    end
    -- A drop-down: a field (`text` is the chosen option's label) with the list under it
    -- while `open`. The kit has no overlay layer, so the list is part of the layout and the rows below move
    -- down. `options`: `{id,label,selected,enabled}`; a click sends `on_change` with the option id, `on_toggle`
    -- opens and closes. The caller keeps `open` (and the list's `scroll` store) and closes it on a choice and
    -- on Escape. `field` (a store) adds a filter line above the list: the caller passes only the matching
    -- options, `empty` is shown for none and `more` for a cut-off tail.
    local SELECT_ROW=sp.huge+sp.sm
    local function select_parts(p)
        local on=p.enabled~=false
        local open=value(p.open,false) and on
        local width=value(p.width,sp.huge*8)
        local field=kit.Button{id="field",width=width,height=SELECT_ROW,padding=0,shrink=0,radius=tokens.radii.small,
            fill="surfaceContainer",hover_fill=on and "surfaceContainerHigh" or "surfaceContainer",border_width=1,
            border_color=open and "primaryVivid" or "outline",aria_label=p.aria_label or p.label,on_activate=maybe(p.on_toggle,on),
            ui.Row{id="field-row",width=width,height=SELECT_ROW,align="center",padding_left=sp.md,padding_right=sp.sm,
                ui.Text{id="value",text=p.text or "",grow=1,shrink=1,height=24,font_size=tx.body*4/3,color=on and "onSurface" or "onSurfaceVariant"},
                ui.Text{id="indicator",text="expand_more",family=tokens.fonts.icon,font_size=tokens.icons.medium*4/3,
                    width=tokens.icons.medium*4/3+2,height=24,shrink=0,color=on and "onSurface" or "onSurfaceVariant"}}}
        if not open then return field,nil,width end
        local searchable=p.field~=nil
        local pop_w=searchable and math.max(width,sp.huge*11) or width
        local inner=pop_w-2*sp.sm-2
        local count=#p.options
        -- Only a list with a `scroll` store is capped; without one the popup holds every option (B0630a).
        local list_h=math.min(math.max(count,1)*SELECT_ROW,p.scroll~=nil and sp.huge*9 or math.huge)
        local rows={}
        for i,o in ipairs(p.options) do
            local picked=o.selected==true
            rows[i]=kit.Button{id="option-"..i,width=inner,height=SELECT_ROW,padding=0,shrink=0,radius=tokens.radii.small,
                selected=picked,fill=picked and "primaryVivid" or "transparent",hover_fill=picked and "primaryVivid" or ui.alpha("primaryVivid",.15),
                aria_label=o.label,on_activate=maybe(ui.action(p.on_change,o.id),on and o.enabled~=false),
                ui.Row{id="option-row",width=inner,height=SELECT_ROW,align="center",padding_left=sp.md,padding_right=sp.md,
                    ui.Text{id="label",text=o.label,grow=1,shrink=1,height=24,font_size=tx.body*4/3,color=picked and "onPrimary" or "onSurface"}}}
        end
        if count==0 and p.empty then
            rows[1]=ui.Text{id="empty",text=p.empty,width=inner,height=SELECT_ROW,padding_left=sp.md,font_size=tx.caption*4/3,color="onSurfaceVariant"}
        end
        local list
        if count*SELECT_ROW>list_h and p.scroll~=nil then
            rows.id="entries";rows.width=inner
            list=ui.Scroll{id="list",scroll=p.scroll,scrollbar=p.scrollbar,width=inner,height=list_h,shrink=0,ui.Column(rows)}
        else
            rows.id="list";rows.width=inner;rows.height=list_h;rows.shrink=0
            list=ui.Column(rows)
        end
        local kids={}
        local height=2*sp.sm+2+list_h
        if searchable then
            kids[1]=kit.TextInput{id="filter",text=p.field,placeholder=p.placeholder,width=inner,height=sp.huge,shrink=0,padding=sp.xs,
                padding_left=sp.sm,radius=tokens.radii.medium,fill="surfaceContainer",aria_label=p.placeholder}
            height=height+sp.huge+sp.sm
        end
        kids[#kids+1]=list
        if (p.more or "")~="" then
            kids[#kids+1]=ui.Text{id="more",text=p.more,width=inner,height=16,shrink=0,font_size=tx.caption*4/3,color="onSurfaceVariant"}
            height=height+16+sp.sm
        end
        kids.id="popup";kids.width=pop_w;kids.height=height;kids.shrink=0;kids.padding=sp.sm;kids.gap=sp.sm
        kids.radius=tokens.radii.medium;kids.fill="surfaceContainer";kids.border_width=1;kids.border_color="outline"
        return field,ui.Column(kids),pop_w,height
    end
    -- The field alone with its list under it, both `width` wide.
    function kit.Select(p)
        local field,popup=select_parts(p)
        return ui.Column{id=p.id,width=p.width or sp.huge*8,shrink=0,gap=sp.xs,field,popup}
    end
    -- A form row (label and description on the left) whose control is a select; the list opens under the row,
    -- right-aligned with the field. `width` is the field's width; `row_width` is the row's (B0591c).
    function kit.SelectRow(p)
        local field,popup,pop_w,height=select_parts(p)
        local row=kit.FormRow{id="row",width=p.row_width,label=p.label,description=p.description,enabled=p.enabled,field}
        if not popup then return ui.Column{id=p.id,width="fill",shrink=0,row} end
        return ui.Column{id=p.id,width="fill",shrink=0,gap=sp.xs,row,
            ui.Row{id="popup-row",width="fill",height=height,shrink=0,justify="end",padding_right=sp.sm,popup}}
    end
    function kit.BlurredArtwork(p) return ui.Image(props(p,{blur=12})) end
    -- Wrapped text. Callers may supply their font's average advance in em (default 0.56).
    -- `max_lines` ends with an ellipsis.
    function kit.Paragraph(p)
        local size=p.font_size or tokens.text.body*4/3
        local advance=p.advance or .56
        assert(type(advance)=="number" and advance>0,"advance must be positive")
        local per=math.max(1,math.floor(p.width/(size*advance)))
        local lines,line={},""
        for word in string.gmatch(p.text or "","%S+") do
            local joined=line=="" and word or line.." "..word
            if line=="" or (utf8.len(joined) or #joined)<=per then line=joined else table.insert(lines,line);line=word end
        end
        if line~="" then table.insert(lines,line) end
        if p.max_lines and #lines>p.max_lines then
            while #lines>p.max_lines do table.remove(lines) end
            local last=tostring(lines[#lines])
            local n=utf8.len(last) or #last
            lines[#lines]=(n>1 and string.sub(last,1,(utf8.offset(last,n) or 1)-1) or "").."…"
        end
        local lh=math.ceil(size*1.35)
        local kids={}
        for i,l in ipairs(lines) do
            kids[i]=ui.Text{id="line-"..i,text=l,width=p.width,height=lh,font_size=size,text_align=p.text_align,color=p.color or "onSurface"}
        end
        return ui.Column(props(kids,{id=p.id,width=p.width,height=math.max(lh,#lines*lh),shrink=0,gap=0,position=p.position,left=p.left,top=p.top}))
    end
    -- Colour pieces (B0060). Colours are RGBA arrays from the caller (any fill accepts them); labels,
    -- actions and sizes are plain arguments, so nothing here knows a palette role set or a product.
    local mono=tokens.fonts.mono
    -- A swatch over a small caption, one button; `selected` draws the ring.
    function kit.ColorSample(p)
        return kit.Button{id=p.id,width=p.width,grow=p.width and 0 or 1,shrink=p.width and 0 or 1,height=p.height or 60,padding=0,radius=tokens.radii.small,fill="transparent",
            hover_fill=ui.alpha("onSurface",.08),aria_label=p.aria_label or p.caption,on_activate=p.on_activate,
            ui.Column{id="sample",width="fill",height="100%",gap=sp.xs,
                ui.Box{id="swatch",width="fill",height=34,radius=tokens.radii.small,fill=p.color,
                    border_width=p.selected and 2 or 0,border_color="onSurface"},
                ui.Text{id="caption",text=p.caption or "",width="fill",height=18,font_size=9*4/3,text_align="center",color="onSurfaceVariant"}}}
    end
    -- `items`: `{id,color,caption,aria_label,action}`; one row of equal samples.
    function kit.ColorSampleRow(p)
        local kids={}
        for i,item in ipairs(p.items) do
            kids[i]=kit.ColorSample{id=item.id,color=item.color,caption=item.caption,aria_label=item.aria_label,
                selected=item.selected,on_activate=item.action,height=p.height,width=p.sample_width}
        end
        return ui.Row(props(kids,{id=p.id,width="fill",height=p.height or 60,shrink=0,gap=7}))
    end
    -- A named colour slot: swatch, label and value; the main area is one button (`on_arm`), the
    -- lock button pins or releases the slot (`on_lock`). `armed` rings the slot, waiting for a sample.
    function kit.ColorTarget(p)
        return ui.Row{id=p.id,width="fill",height=54,shrink=0,gap=0,align="center",radius=12,fill="surfaceContainer",
            border_width=p.armed and 2 or 1,border_color=p.armed and "primaryVivid" or "outline",
            kit.Button{id="main",grow=1,height=52,padding=0,padding_left=12,radius=12,fill="transparent",hover_fill=ui.alpha("onSurface",.06),
                aria_label=p.aria_label or p.label,on_activate=p.on_arm,
                ui.Row{id="main-row",grow=1,height=52,gap=10,align="center",
                    ui.Box{id="swatch",width=30,height=30,radius=tokens.radii.small,fill=p.color,shrink=0},
                    ui.Text{id="label",text=p.label,width=64,height=20,shrink=0,font_size=tokens.text.caption*4/3,color="onSurface"},
                    ui.Text{id="value",text=p.value or "",grow=1,height=20,family=mono,font_size=9*4/3,color="onSurfaceVariant"}}},
            kit.IconButton{id="lock",text=p.locked and "lock" or "lock_open",aria_label=p.lock_label,width=34,height=34,padding=0,
                fill="transparent",on_activate=p.on_lock}}
    end
    -- Tabs as text with an underline on the chosen one. `items`: `{id,label,selected}`.
    function kit.TabStrip(p)
        local kids={}
        for i,item in ipairs(p.items) do
            kids[i]=kit.Button{id=item.id,height=42,padding=0,padding_left=sp.sm,padding_right=sp.sm,radius=tokens.radii.full,
                fill="transparent",hover_fill=ui.alpha("onSurface",.06),aria_label=item.label,on_activate=ui.action(p.on_change,p.change_arg and p.change_arg(item.id) or item.id),
                ui.Column{id=item.id.."-col",height=42,justify="end",align="center",
                    ui.Text{id="label",text=item.label,height=38,width=item.label and (#item.label*8+4) or 40,font_size=tokens.text.caption*4/3,text_align="center",
                        color=item.selected and "onSurface" or "onSurfaceVariant"},
                    ui.Box{id="line",width="100%",height=2,radius=1,fill=item.selected and "primaryVivid" or "transparent"}}}
        end
        return ui.Row(props(kids,{id=p.id,height=42,gap=sp.xl,align="center"}))
    end
    -- Compact toggle chips, `per_row` to a line (the kit has no wrapping row). `items`: `{id,label,selected}`.
    function kit.ChipRow(p)
        local lines=chip_lines(p.items,p.per_row or 4,type(p.width)=="number" and p.width or nil)
        for _,line in ipairs(lines) do
            for j,item in ipairs(line) do
                line[j]=kit.Button{id=item.id,height=32,padding=sp.xs,radius=p.radius,padding_left=sp.md,padding_right=sp.md,shrink=0,
                    width=(item.width or 2*sp.md+8+(utf8.len(item.label) or 4)*9),text=item.label,text_align="center",selected=item.selected,
                    fill=item.selected and "primaryContainer" or "surfaceContainer",color=item.selected and "onPrimaryContainer" or "onSurface",
                    hover_fill=item.selected and hover_tint("primaryContainer") or nil,
                    aria_label=item.label,on_activate=maybe(ui.action(p.on_change,p.change_arg and p.change_arg(item.id) or item.id),item.enabled~=false)}
            end
        end
        local rows={}
        for i,l in ipairs(lines) do rows[i]=ui.Row(props(l,{id="line-"..i,gap=6})) end
        return ui.Column(props(rows,{id=p.id,gap=6,shrink=0}))
    end
    -- An image with an invisible `cols` x `rows` hit grid; a hit sends the cell centre as fractions of
    -- the box: `on_pick` is an action name and `pick_arg(x,y)` builds its argument. The image slot
    -- (`icon`) is filled by the host; the host maps fractions to the painted part of the image.
    function kit.ImagePick(p)
        local cols,rows=p.cols or 16,p.rows or 10
        local lines={}
        for r=0,rows-1 do
            local cells={}
            for c=0,cols-1 do
                cells[c+1]=ui.Button{drag=false,id="cell-"..c,grow=1,height="100%",padding=0,radius=0,fill=ui.alpha("surface",0),
                    aria_label=p.aria_label,on_activate=ui.action(p.on_pick,p.pick_arg((c+.5)/cols,(r+.5)/rows)),
                    ui.Box{id="hit",width="100%",height="100%",fill=ui.alpha("surface",0)}}
            end
            lines[r+1]=ui.Row(props(cells,{id="row-"..r,width="100%",grow=1,gap=0}))
        end
        return ui.Box{id=p.id,width=p.width,height=p.height,radius=p.radius or 0,
            ui.Image{id="image",position="absolute",left=0,top=0,width=p.width,height=p.height,icon=p.icon,aria_label=p.aria_label},
            ui.Column(props(lines,{id="hits",position="absolute",left=0,top=0,width=p.width,height=p.height,gap=0}))}
    end
    -- A miniature desktop drawn from a colour map (role -> RGBA): bar with logo mark and workspace
    -- chips, a window, a terminal and a notification. `p.labels` carries the sample texts and
    -- `p.image` the wallpaper slot (cropped by the host). Geometry follows the card size.
    function kit.PreviewCard(p)
        local w,h=p.width,p.height
        local colors=p.colors or {}
        local fallback=colors.onSurface or {232,232,232,255}
        local function c(role) return colors[role] or fallback end
        local L=p.labels or {}
        local condensed=p.compact or h<260
        local win_h=p.compact and math.min(100,h-50) or condensed and 80 or math.min(160,h-160)
        local win_y=condensed and 40 or 50
        local small=9*4/3
        local kids={}
        local function add(node) table.insert(kids,node) end
        if p.image and p.image~="" then
            add(ui.Image{id="wallpaper",position="absolute",left=5,top=condensed and 30 or 35,width=w-10,height=h-(condensed and 35 or 40),icon=p.image,aria_label=L.wallpaper})
        end
        for i,role in ipairs{"primary","secondary","tertiary"} do
            add(ui.Box{id="mark-"..i,position="absolute",left=10+(i-1)*5,top=10+(i-1)*3,width=10,height=10,radius=3,fill=c(role)})
        end
        for i,role in ipairs{"primary","secondary","tertiary"} do
            local filled=i==1 or p.workspace_colors
            local on={"onPrimary","onSecondary","onTertiary"}
            add(ui.Box{id="ws-"..i,position="absolute",left=40+(i-1)*29,top=8,width=24,height=20,radius=5,fill=filled and c(role) or "transparent",
                ui.Text{id="n",position="absolute",left=0,top=2,width=24,height=16,text=tostring(i),font_size=8*4/3,text_align="center",color=filled and c(on[i]) or c("onSurface")}})
        end
        add(ui.Text{id="brand",position="absolute",left=w-73,top=10,width=60,height=16,text=L.brand or "",font_size=small,color=c("onSurface")})
        local win={ui.Box{id="head",position="absolute",left=0,top=0,width=w-28,height=27,radius=9,fill=c("surfaceContainerHigh")},
            ui.Text{id="title",position="absolute",left=12,top=6,width=120,height=16,text=L.files or "",font_size=small,color=c("onSurface")}}
        for i,line in ipairs(L.lines or {}) do
            if i<=(condensed and 2 or 3) then
                table.insert(win,ui.Text{id="line-"..i,position="absolute",left=12,top=40+(i-1)*15.6,width=120,height=16,text=line,font_size=small,color=c("onSurface")})
            end
        end
        table.insert(win,ui.Box{id="open",position="absolute",left=w-28-105,top=44,width=90,height=29,radius=6,fill=c("primary"),
            ui.Text{id="label",position="absolute",left=0,top=6,width=90,height=16,text=L.open or "",font_size=small,text_align="center",color=c("onPrimary")}})
        table.insert(win,ui.Box{id="rule",position="absolute",left=w-28-105,top=condensed and 76 or 84,width=90,height=3,fill=c("secondary")})
        add(ui.Box(props(win,{id="window",position="absolute",left=14,top=win_y,width=w-28,height=win_h,radius=9,fill=c("surfaceContainer")})))
        if not p.compact then
            local th=condensed and 68 or 82
            add(ui.Box{id="terminal",position="absolute",left=14,top=h-th-10,width=(w-34)*.52,height=th,radius=7,fill=c("surfaceContainerLowest"),
                ui.Text{id="t1",position="absolute",left=9,top=condensed and 7 or 9,width=120,height=14,text=L.build or "",family=mono,font_size=8*4/3,color=c("onSurface")},
                ui.Text{id="t2",position="absolute",left=9,top=condensed and 27 or 31,width=120,height=14,text=L.ready or "",font_size=8*4/3,color=c("green")},
                ui.Text{id="t3",position="absolute",left=9,top=condensed and 45 or 53,width=120,height=14,text=L.warning or "",font_size=8*4/3,color=c("yellow")}})
            local nw=w*.43-14
            add(ui.Box{id="notice",position="absolute",left=w*.57,top=h-67-10,width=nw,height=67,radius=8,fill=c("primaryContainer"),
                ui.Text{id="n1",position="absolute",left=9,top=9,width=nw-18,height=14,text=L.message or "",font_size=8*4/3,color=c("onPrimaryContainer")},
                ui.Text{id="n2",position="absolute",left=9,top=24,width=nw-18,height=14,text=L.message_detail or "",font_size=8*4/3,color=c("onPrimaryContainer")}})
        end
        return ui.Box(props(kids,{id=p.id,width=w,height=h,shrink=0,radius=14,fill=c("frame"),border_width=1,border_color=c("outline"),aria_label=p.aria_label}))
    end
    return kit
end
