-- Lava at one of its two frames: a dark crust that breaks over the glow, its cracks drifting.
return function(frame: number)
    return gg.ledge({ rounded = 0.12, edge = 0.03, waves = 2, soft = 0.1, seed = 11 }, function(ground)
        local cracks = gg.cells(0.34, 0.1, 20 + frame)
        local melt = ground:paint("#f0641a"):mottled(0.3, 4, { seed = frame }):patched("#ffc23a", 0.4, 5, 0.4, { seed = frame })
        local crust = ground:moved{0, -0.03, 0}:meet(gg.inside(0.03)):carved(cracks, 0.12):blend(ground:moved{0, 0.05, 0}, 0.02):paint("#8c2a12"):mottled(0.3, 7):lined(cracks, "#ff9a2a"):bumpy(0.01, 12)
        local top = ground:grown(0.02):meet(gg.top(0.08, 0.6)):paint("#ffd860")
        return { melt, crust, top }
    end)
end
