#!/usr/bin/env python3
"""GTK4 client recording each click with the monitor it arrived on.

The whole window, title bar included, is one flat colour that nothing else in
the workspace has, so a screenshot shows where its edges are.
"""
import json
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gtk  # noqa: E402

receipt = sys.argv[1]
COLOUR = "#ff00ff"


def monitor(window):
    surface = window.get_surface()
    found = surface.get_display().get_monitor_at_surface(surface)
    return {"connector": found.get_connector(), "scale": found.get_scale_factor()}


def activate(app):
    style = Gtk.CssProvider()
    style.load_from_data(
        f"window, headerbar, label {{ background: {COLOUR}; border-radius: 0; box-shadow: none; }}".encode()
    )
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), style, Gtk.STYLE_PROVIDER_PRIORITY_USER)
    window = Gtk.ApplicationWindow(application=app, title="COSMIC outputs fixture")
    window.set_default_size(360, 240)
    area = Gtk.Label(label="click")
    click = Gtk.GestureClick()

    def pressed(_gesture, _count, x, y):
        with open(receipt, "a") as out:
            out.write(json.dumps({"x": x, "y": y, "monitor": monitor(window)}) + "\n")

    click.connect("pressed", pressed)
    area.add_controller(click)
    window.set_child(area)
    window.present()


app = Gtk.Application(application_id="dev.agentworkspace.CosmicOutputsFixture")
app.connect("activate", activate)
app.run([])
