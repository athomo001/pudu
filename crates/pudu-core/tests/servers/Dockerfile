# Servidores de prueba para `cargo test -p pudu-core --test servers -- --ignored`.
# Contraseña y certificado son de usar y tirar: solo escucha en 127.0.0.1.
FROM alpine:3.22
RUN apk add --no-cache openssh sudo xclip vsftpd openssl rclone xvfb x11vnc xsetroot xrdp xorgxrdp xorg-server xterm \
 && adduser -D tester && echo 'tester:prueba-123' | chpasswd \
 && echo 'tester ALL=(ALL) ALL' > /etc/sudoers.d/tester \
 && ssh-keygen -A \
 && sed -i 's/^#\?PasswordAuthentication.*/PasswordAuthentication yes/; s/^#\?AllowTcpForwarding.*/AllowTcpForwarding yes/' /etc/ssh/sshd_config \
 && openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost \
      -addext 'subjectAltName=DNS:localhost' -addext 'basicConstraints=critical,CA:FALSE' \
      -keyout /etc/test.key -out /etc/test.crt \
 && mkdir -p /srv/dav && echo hola > /srv/dav/saludo.txt && chown -R tester /srv/dav \
 && echo hola > /home/tester/saludo.txt && chown tester /home/tester/saludo.txt \
 && printf '%s\n' listen=YES anonymous_enable=NO local_enable=YES write_enable=YES \
      ssl_enable=YES force_local_logins_ssl=NO force_local_data_ssl=NO require_ssl_reuse=NO \
      rsa_cert_file=/etc/test.crt rsa_private_key_file=/etc/test.key \
      pasv_enable=YES pasv_min_port=30000 pasv_max_port=30009 pasv_address=127.0.0.1 \
      seccomp_sandbox=NO > /etc/vsftpd/vsftpd.conf
COPY start.sh /start.sh
CMD ["sh", "/start.sh"]
