# Dolphin plugins for KDE Frameworks 5 (Plasma 5.27). Needs g++, moc and the
# development packages of Qt 5 and KIO: `libkf5kio-dev` on Debian and Ubuntu.
# SYSROOT: where those are, if unpacked elsewhere instead of installed.
SYSROOT ?=
LIBDIR  ?= /usr/lib/x86_64-linux-gnu
BUILD   ?= build
PREFIX  ?= $(HOME)/.local
PLUGINS  = $(PREFIX)/lib/qt5/plugins/kf5
ICONS    = $(PREFIX)/share/icons/hicolor/scalable/emblems
ENV_DIR  = $(HOME)/.config/plasma-workspace/env

QT   = $(SYSROOT)/usr/include/x86_64-linux-gnu/qt5
QTI  = $(QT)
KF   = $(SYSROOT)/usr/include/KF5
MOC ?= $(SYSROOT)/usr/lib/qt5/bin/moc

INCLUDES = -isystem $(QTI) $(foreach m,Core Gui Widgets DBus Network Xml Concurrent,-isystem $(QTI)/Qt$(m)) \
	-isystem $(KF) $(foreach m,$(notdir $(wildcard $(KF)/*)),-isystem $(KF)/$(m))
CXXFLAGS ?= -O2
FLAGS = -std=c++17 -fPIC -Wall -Wextra -Werror -fvisibility=hidden -DQT_NO_KEYWORDS $(INCLUDES) $(CXXFLAGS)
LIBS  = -L$(SYSROOT)$(LIBDIR) -L$(LIBDIR) -lKF5KIOWidgets -lKF5KIOCore -lKF5CoreAddons -lQt5Widgets -lQt5Gui -lQt5Core

all: $(BUILD)/astradrive_overlays.so $(BUILD)/astradrive_actions.so

$(BUILD)/astradrive_%.so: %.cpp status.h actions.json
	@mkdir -p $(BUILD)
	$(MOC) $(subst -isystem ,-I,$(INCLUDES)) -I. $< -o $(BUILD)/$*.moc
	$(CXX) $(FLAGS) -I$(BUILD) -I. -shared $< -o $@ $(LIBS) -Wl,--no-undefined

# Plasma reads the folder of user plugins from the environment at login.
install: all
	install -Dm755 $(BUILD)/astradrive_overlays.so $(PLUGINS)/overlayicon/astradrive_overlays.so
	install -Dm755 $(BUILD)/astradrive_actions.so $(PLUGINS)/kfileitemaction/astradrive_actions.so
	install -Dm644 -t $(ICONS) icons/*.svg
	install -d $(ENV_DIR)
	printf '%s\n' 'export QT_PLUGIN_PATH="$(PREFIX)/lib/qt5/plugins$${QT_PLUGIN_PATH:+:$$QT_PLUGIN_PATH}"' > $(ENV_DIR)/astradrive-dolphin.sh

uninstall:
	rm -f $(PLUGINS)/overlayicon/astradrive_overlays.so $(PLUGINS)/kfileitemaction/astradrive_actions.so $(ENV_DIR)/astradrive-dolphin.sh $(ICONS)/emblem-astradrive-*.svg

clean:
	rm -rf $(BUILD)

.PHONY: all install uninstall clean
