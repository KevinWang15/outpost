"""Finder layout for the bundled Outpost app. dmgbuild supplies defines."""

defines: dict[str, str]
files = [defines["app"]]
symlinks = {"Applications": "/Applications"}
background = defines["background"]
format = "UDZO"
window_rect = ((160, 120), (660, 360))
show_status_bar = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
icon_size = 94
text_size = 13
icon_locations = {"Outpost.app": (173, 218), "Applications": (487, 218)}
