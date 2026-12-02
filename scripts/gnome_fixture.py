#!/usr/bin/env python3
"""Native GTK fixture records client-side input and allocation evidence."""
import gi
import json
import os
from pathlib import Path
import sys
gi.require_version('Gtk', '4.0')
from gi.repository import Gtk, GLib
output = Path(sys.argv[1])
state = {'clicks': 0, 'activations': 0, 'text': '', 'scrolls': [], 'motions': []}
app = Gtk.Application(application_id=os.environ.get('GNOME_FIXTURE_APP_ID','org.agent_sh.GnomeFixture'))
def save():
    state.update(scale=window.get_scale_factor(), width=window.get_width(), height=window.get_height())
    state['caret'] = entry.get_position()
    ok, bounds = button.compute_bounds(window)
    if ok: state['button_rect']=[bounds.get_x(),bounds.get_y(),bounds.get_width(),bounds.get_height()]
    ok, bounds = entry.compute_bounds(window)
    if ok: state['entry_rect']=[bounds.get_x(),bounds.get_y(),bounds.get_width(),bounds.get_height()]
    state['role'] = entry.get_accessible_role().value_nick
    state['accessible_caret_setter'] = any(
        method.get_name() == 'set_caret_position' for method in Gtk.AccessibleText.__info__.get_vfuncs())
    output.write_text(json.dumps(state))
def activate(app):
    global window, button, entry
    window = Gtk.ApplicationWindow(application=app, title='Native GNOME fixture')
    window.set_default_size(480, 320)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    window.set_child(box)
    # GNOME_FIXTURE_ENTRY_ROLE=search-box exposes AT-SPI role "entry", as
    # Chromium, Firefox and Electron fields do.
    if os.environ.get('GNOME_FIXTURE_ENTRY_ROLE') == 'search-box':
        entry = Gtk.Text(accessible_role=Gtk.AccessibleRole.SEARCH_BOX)
    else:
        entry = Gtk.Entry()
    if os.environ.get('GNOME_FIXTURE_MAX_LENGTH'):
        entry.set_max_length(int(os.environ['GNOME_FIXTURE_MAX_LENGTH']))
    rejected = os.environ.get('GNOME_FIXTURE_REJECT_TEXT')
    if rejected:
        def filter_input(editable, text, _length, _position):
            if text == rejected:
                editable.stop_emission_by_name('insert-text')
        entry.connect('insert-text', filter_input)
    entry.set_placeholder_text('Native text input')
    def activated(_):
        state['activations'] += 1
        save()
    entry.connect('activate', activated)
    entry.connect('changed', lambda e: (state.update(text=e.get_text()), save()))
    box.append(entry)
    button = Gtk.Button(label='Native click target')
    button.set_size_request(-1, 80)
    def clicked(_):
        state['clicks'] += 1
        save()
    button.connect('clicked', clicked)
    box.append(button)
    scroll = Gtk.EventControllerScroll.new(Gtk.EventControllerScrollFlags.BOTH_AXES)
    def scrolled(_c, dx, dy):
        state['scrolls'].append([dx, dy])
        save()
        return True
    scroll.connect('scroll', scrolled)
    window.add_controller(scroll)
    motion = Gtk.EventControllerMotion.new()
    def moved(_c, x, y):
        state['motions'] = [x, y]
        save()
    motion.connect('motion', moved)
    window.add_controller(motion)
    window.present()
    entry.grab_focus()
    GLib.timeout_add(200, lambda: (save(), True)[1])
app.connect('activate', activate)
app.run([])
