/usr/sbin/sshd
vsftpd /etc/vsftpd/vsftpd.conf &
rclone serve webdav /srv/dav --addr :8443 --cert /etc/test.crt --key /etc/test.key --user tester --pass prueba-123 &
Xvfb :9 -noreset -screen 0 640x480x24 &
sleep 2
DISPLAY=:9 xsetroot -solid '#336699'
x11vnc -display :9 -rfbport 5900 -passwd prueba-123 -forever -shared -quiet &
xrdp-sesman &
exec xrdp --nodaemon
