#!/usr/bin/env python3
"""Makes the server on Oracle's cloud, out of nothing but what Oracle gives away for good.

The workflow Oracle (.github/workflows/oracle.yml) runs this with an API key for the account. By hand
it is the same:

    OCI_CLI_USER=ocid1.user... OCI_CLI_TENANCY=ocid1.tenancy... OCI_CLI_FINGERPRINT=12:34:... \\
    OCI_CLI_KEY_CONTENT="$(cat key.pem)" OCI_CLI_REGION=eu-frankfurt-1 python3 hosting/oracle-machine.py [--plan]

Every run leaves the account the same way: a compartment `nacre` with one network, one reserved public
address, one Arm machine with 2 processors and 12 GB of memory and a 150 GB disk (or, when Oracle has
no room for one and NACRE_SMALL_MACHINE says yes, one of the small AMD machines), and
hosting/oracle-setup.sh as the machine's start script. No copies of the whole disk: they would bring
back messages that the server deleted (DECISIONS.md #52). What is there is kept, what is missing is
made, and a machine that Oracle stopped is started again. Before it makes anything it adds up what the
whole account uses already, and stops if the always-free amounts would be passed: that is where a bill
would begin. --plan only says what it would do.

Settings, all optional:
    NACRE_LETSENCRYPT_TERMS  yes, once you accept https://letsencrypt.org/repository/; needed for a new machine
    NACRE_SSH_KEY            a public key that may log in as ubuntu; without it port 22 stays shut
    NACRE_NAME               the server's own name, and NACRE_TURN_NAME the one for calls; else made of the address
    NACRE_DISK_GB            the disk, 150 by default; NACRE_DISK_VPUS its speed, 10 as Oracle has it, or 0 for the slow tier
    NACRE_WAIT               minutes to keep asking when Oracle has no room for an Arm machine, 25 by default
    NACRE_ONLY_KEEP          yes: look after what a run before asked for, and ask for nothing new (the timer's runs)
    NACRE_SMALL_MACHINE      yes: when the wait for an Arm machine is over, ask for one of Oracle's small AMD machines (1 GB)
"""

import argparse
import base64
import os
import re
import sys
import time
from pathlib import Path

import oci
from oci.core import models as core
from oci.identity import models as identity

# Oracle's always-free amounts, from https://docs.oracle.com/en-us/iaas/Content/FreeTier/resourceref.htm
# in December 2026. A month has up to 744 hours: 1,500 processor-hours and 9,000 GB-hours of
# VM.Standard.A1.Flex are 2 processors and 12 GB for the whole month. Everything counts for the whole
# account, and only in its home region.
FREE_OCPUS = 2
FREE_MEMORY_GB = 12
FREE_DISK_GB = 200
FREE_VCNS = 2
SHAPE = "VM.Standard.A1.Flex"
# The other machines Oracle gives away: two small AMD ones, an eighth of a processor and 1 GB each.
# For when no Arm host has room for weeks: enough for a test with a few people, not for a crowd.
SMALL_SHAPE = "VM.Standard.E2.1.Micro"
FREE_SMALL_MACHINES = 2
SMALL_DISK_GB = 50

NAME = "nacre"
TAG = {"nacre": "server"}
GONE = ("TERMINATED", "TERMINATING")

here = Path(__file__).resolve().parent


def say(*words):
    print("oracle:", *words, flush=True)


class Stop(Exception):
    """Something the account's owner has to settle first."""


class Planned:
    """Stands for a thing that --plan would make."""

    id = None

    def __getattr__(self, name):
        return None


def everything(call, *args, **kwargs):
    """All pages of a list."""
    return oci.pagination.list_call_get_all_results(call, *args, **kwargs).data


def first(things, default=None):
    return next(iter(things), default)


def until(fetch, done, what, seconds=900, pause=10):
    """Asks again until done(thing) holds, or the time is up."""
    end = time.monotonic() + seconds
    while True:
        thing = fetch()
        if done(thing):
            return thing
        if time.monotonic() > end:
            raise Stop(f"{what} didn't come about in {seconds // 60} minutes")
        time.sleep(pause)


def is_state(*states):
    return lambda thing: thing is not None and thing.lifecycle_state in states


class Settings:
    def __init__(self, env):
        self.letsencrypt = env.get("NACRE_LETSENCRYPT_TERMS", "") == "yes"
        self.ssh_key = env.get("NACRE_SSH_KEY", "").strip()
        self.name = env.get("NACRE_NAME", "").strip().lower()
        self.turn_name = env.get("NACRE_TURN_NAME", "").strip().lower()
        self.disk_gb = int(env.get("NACRE_DISK_GB") or 150)
        self.disk_vpus = int(env.get("NACRE_DISK_VPUS") or 10)
        self.wait_minutes = int(env.get("NACRE_WAIT") or 25)
        self.only_keep = env.get("NACRE_ONLY_KEEP", "") == "yes"
        self.small = env.get("NACRE_SMALL_MACHINE", "") == "yes"
        if not 50 <= self.disk_gb <= FREE_DISK_GB:
            raise Stop(f"NACRE_DISK_GB has to be between 50 and {FREE_DISK_GB}")
        if self.disk_vpus not in (0, 10):
            raise Stop("NACRE_DISK_VPUS is 10 or 0: anything faster costs money")
        if bool(self.name) != bool(self.turn_name):
            raise Stop("NACRE_NAME and NACRE_TURN_NAME go together")
        # They go into a shell script that runs as root on the machine, so only what a host name is made of.
        for label in (self.name, self.turn_name):
            if label and not re.fullmatch(r"[a-z0-9.-]{1,253}", label):
                raise Stop("NACRE_NAME and NACRE_TURN_NAME are host names: letters, digits, dots and dashes")


def account(env=os.environ):
    """The API key, in the names that Oracle's own tools use."""
    config = {}
    for key in ("user", "tenancy", "fingerprint", "key_content", "region"):
        config[key] = env.get(f"OCI_CLI_{key.upper()}", "").strip()
        if not config[key]:
            raise Stop(f"OCI_CLI_{key.upper()} is missing. docs/HOSTING.md says where it comes from")
    if env.get("OCI_CLI_PASSPHRASE"):
        config["pass_phrase"] = env["OCI_CLI_PASSPHRASE"]
    oci.config.validate_config(config)
    return config


class Cloud:
    """The account, through the four services that are needed."""

    def __init__(self, identity_client, network, compute, storage, tenancy, region, plan=False):
        self.identity, self.network, self.compute, self.storage = identity_client, network, compute, storage
        self.tenancy, self.region, self.plan = tenancy, region, plan
        self.made = []

    @classmethod
    def from_config(cls, config, plan):
        retry = oci.retry.DEFAULT_RETRY_STRATEGY
        return cls(
            oci.identity.IdentityClient(config, retry_strategy=retry),
            oci.core.VirtualNetworkClient(config, retry_strategy=retry),
            oci.core.ComputeClient(config, retry_strategy=retry),
            oci.core.BlockstorageClient(config, retry_strategy=retry),
            config["tenancy"],
            config["region"],
            plan,
        )

    def make(self, what, call, *args):
        """Makes one thing, or says that it would in a plan."""
        if self.plan:
            say(f"{what}: would be made")
            return Planned()
        thing = call(*args).data
        say(f"{what}: made")
        self.made.append(what)
        return thing


def home_region(cloud):
    """Always-free things live in the home region only. Elsewhere the same things cost money."""
    home = first(r for r in everything(cloud.identity.list_region_subscriptions, cloud.tenancy) if r.is_home_region)
    if home is None:
        raise Stop("The account has no home region?")
    if cloud.region.lower() not in (home.region_name.lower(), home.region_key.lower()):
        raise Stop(f"The free resources live in the home region {home.region_name}. Set OCI_CLI_REGION to that")
    say(f"Home region {home.region_name}")


def compartments(cloud):
    """Every compartment of the account that is in use, the root included."""
    found = everything(
        cloud.identity.list_compartments, cloud.tenancy, compartment_id_in_subtree=True, access_level="ANY"
    )
    return [c for c in found if c.lifecycle_state == "ACTIVE"]


def own_compartment(cloud, all_compartments):
    """A compartment of its own, so that a key for this script needs rights to nothing else."""
    ours = first(c for c in all_compartments if c.name == NAME)
    if ours:
        say(f"Compartment {NAME}: there")
        return ours
    ours = cloud.make(
        f"Compartment {NAME}",
        cloud.identity.create_compartment,
        identity.CreateCompartmentDetails(
            compartment_id=cloud.tenancy, name=NAME, description="The Nacre server. Made by hosting/oracle-machine.py"
        ),
    )
    if ours.id:
        # New compartments take a while to be known everywhere.
        def known():
            try:
                cloud.network.list_vcns(ours.id)
                return True
            except oci.exceptions.ServiceError as error:
                if error.status == 404:
                    return False
                raise

        until(known, bool, "The new compartment", seconds=180, pause=10)
    return ours


def find_machine(cloud, compartment):
    """Our machine, if there is one."""
    if not compartment.id:
        return None
    ours = [
        i
        for i in everything(cloud.compute.list_instances, compartment.id)
        if i.display_name == NAME and i.lifecycle_state not in GONE
    ]
    if len(ours) > 1:
        raise Stop(f"There are {len(ours)} machines named {NAME} in the compartment. Take away all but one")
    return first(ours)


def disk_of(cloud, compartment, machine):
    """The disk the machine starts from."""
    if machine is None or not machine.id:
        return None
    attached = first(
        a
        for a in everything(
            cloud.compute.list_boot_volume_attachments, machine.availability_domain, compartment.id, instance_id=machine.id
        )
        if a.lifecycle_state in ("ATTACHED", "ATTACHING")
    )
    return cloud.storage.get_boot_volume(attached.boot_volume_id).data if attached else None


class Usage:
    """What the account uses apart from our own things, against the always-free amounts."""

    def __init__(self):
        self.ocpus = self.memory = self.disk = self.vcns = self.small = 0
        self.lines = []


def usage(cloud, all_compartments, machine, disk, domains):
    """Adds up what everything else in the account uses. A thing we can't look at stops the run,
    since a bill could hide there."""
    use = Usage()
    own_disk_id = disk.id if disk else None
    own_machine_id = machine.id if machine else None
    try:
        for c in [cloud.tenancy] + [c.id for c in all_compartments]:
            for i in everything(cloud.compute.list_instances, c):
                if i.id != own_machine_id and i.shape == SHAPE and i.lifecycle_state not in GONE and i.shape_config:
                    use.ocpus += i.shape_config.ocpus or 0
                    use.memory += i.shape_config.memory_in_gbs or 0
                    use.lines.append(f"machine {i.display_name}: {i.shape_config.ocpus:g} processors, {i.shape_config.memory_in_gbs:g} GB")
                if i.id != own_machine_id and i.shape == SMALL_SHAPE and i.lifecycle_state not in GONE:
                    use.small += 1
                    use.lines.append(f"small machine {i.display_name}")
            for domain in domains:
                for v in everything(cloud.storage.list_boot_volumes, availability_domain=domain, compartment_id=c):
                    if v.id != own_disk_id and v.lifecycle_state not in GONE:
                        use.disk += v.size_in_gbs
                        use.lines.append(f"disk {v.display_name}: {v.size_in_gbs} GB")
            for v in everything(cloud.storage.list_volumes, compartment_id=c):
                if v.lifecycle_state not in GONE:
                    use.disk += v.size_in_gbs
                    use.lines.append(f"volume {v.display_name}: {v.size_in_gbs} GB")
            for v in everything(cloud.network.list_vcns, c):
                if v.lifecycle_state not in GONE and v.display_name != NAME:
                    use.vcns += 1
    except oci.exceptions.ServiceError as error:
        if error.status in (401, 404):
            raise Stop(
                "The key may not look at everything in the account, so it can't tell what is free. "
                "Give its group 'inspect all-resources in tenancy', see docs/HOSTING.md"
            ) from error
        raise
    say(
        f"The rest of the account uses {use.ocpus:g} of {FREE_OCPUS} processors, {use.memory:g} of {FREE_MEMORY_GB} GB, "
        f"{use.disk} of {FREE_DISK_GB} GB of disk, {use.vcns} of {FREE_VCNS} networks, {use.small} of {FREE_SMALL_MACHINES} small machines"
    )
    for line in use.lines:
        say(f"  {line}")
    return use


def room_for_machine(use, settings, new_disk, shape=SHAPE):
    """Stops before a machine that would cost money."""
    if shape == SMALL_SHAPE:
        if use.small + 1 > FREE_SMALL_MACHINES:
            raise Stop(
                f"The account has {use.small} small machines already, all that are free. Take one away first, "
                "or the server would cost money"
            )
        if new_disk and use.disk + SMALL_DISK_GB > FREE_DISK_GB:
            raise Stop(
                f"Other disks use {use.disk} GB; with the small machine's {SMALL_DISK_GB} GB that passes the free "
                f"{FREE_DISK_GB} GB. Take some away"
            )
        return
    if use.ocpus + FREE_OCPUS > FREE_OCPUS or use.memory + FREE_MEMORY_GB > FREE_MEMORY_GB:
        raise Stop(
            f"Another Arm machine uses {use.ocpus:g} processors and {use.memory:g} GB of the free {FREE_OCPUS} and "
            f"{FREE_MEMORY_GB} GB. Take it away first, or the server would cost money"
        )
    if new_disk and use.disk + settings.disk_gb > FREE_DISK_GB:
        raise Stop(
            f"Other disks use {use.disk} GB; with the server's {settings.disk_gb} GB that passes the free {FREE_DISK_GB} GB. "
            "Take some away, or set NACRE_DISK_GB lower"
        )


def own_vcn(cloud, compartment, use):
    ours = first(
        v for v in everything(cloud.network.list_vcns, compartment.id, display_name=NAME) if v.lifecycle_state not in GONE
    ) if compartment.id else None
    if ours:
        say(f"Network {NAME}: there")
        return ours
    if use.vcns >= FREE_VCNS:
        raise Stop(f"The account has {use.vcns} networks already, the free number. Take one away first")
    ours = cloud.make(
        f"Network {NAME}",
        cloud.network.create_vcn,
        core.CreateVcnDetails(
            compartment_id=compartment.id, cidr_blocks=["10.0.0.0/16"], display_name=NAME, dns_label=NAME, freeform_tags=TAG
        ),
    )
    if ours.id:
        ours = until(lambda: cloud.network.get_vcn(ours.id).data, is_state("AVAILABLE"), "The network", seconds=300)
    return ours


def doors(ssh):
    """What may come in: the ports of docs/HOSTING.md, and SSH only for someone with a key."""
    anyone = {"source": "0.0.0.0/0", "source_type": "CIDR_BLOCK"}
    rules = []
    tcp = [(80, "Web, for the certificate"), (443, "Chats, files and calls"), (7881, "Calls over TCP")]
    if ssh:
        tcp.append((22, "SSH"))
    for port, why in tcp:
        rules.append(
            core.IngressSecurityRule(
                protocol="6", tcp_options=core.TcpOptions(destination_port_range=core.PortRange(min=port, max=port)), description=why, **anyone
            )
        )
    for port, why in [(3478, "Calls through TURN"), (7882, "Calls over UDP")]:
        rules.append(
            core.IngressSecurityRule(
                protocol="17", udp_options=core.UdpOptions(destination_port_range=core.PortRange(min=port, max=port)), description=why, **anyone
            )
        )
    rules.append(
        core.IngressSecurityRule(
            protocol="1", icmp_options=core.IcmpOptions(type=3, code=4), description="Packets that were too big", **anyone
        )
    )
    return rules


def rule_key(rule):
    """A rule, without the words about it."""
    ports = None
    for options in (rule.tcp_options, rule.udp_options):
        if options and options.destination_port_range:
            ports = (options.destination_port_range.min, options.destination_port_range.max)
    icmp = (rule.icmp_options.type, rule.icmp_options.code) if rule.icmp_options else None
    where = getattr(rule, "source", None) or getattr(rule, "destination", None)
    return (rule.protocol, where, bool(rule.is_stateless), ports, icmp)


def own_network(cloud, compartment, use, settings):
    """The network, its way to the internet, its doors, and a subnet for the machine."""
    vcn = own_vcn(cloud, compartment, use)
    if not vcn.id:
        say("Internet gateway, routes, doors and subnet: would be made")
        return Planned()
    gateway = first(
        g for g in everything(cloud.network.list_internet_gateways, compartment.id, vcn_id=vcn.id) if g.lifecycle_state not in GONE
    )
    if gateway:
        say("Internet gateway: there")
    else:
        gateway = cloud.make(
            "Internet gateway",
            cloud.network.create_internet_gateway,
            core.CreateInternetGatewayDetails(compartment_id=compartment.id, vcn_id=vcn.id, display_name=NAME, is_enabled=True, freeform_tags=TAG),
        )
    routes = cloud.network.get_route_table(vcn.default_route_table_id).data
    wanted = [core.RouteRule(destination="0.0.0.0/0", destination_type="CIDR_BLOCK", network_entity_id=gateway.id, description="Everything out")]
    have = {(r.destination, r.network_entity_id) for r in routes.route_rules}
    if have == {(r.destination, r.network_entity_id) for r in wanted}:
        say("Route to the internet: there")
    elif not cloud.plan:
        cloud.network.update_route_table(routes.id, core.UpdateRouteTableDetails(route_rules=wanted))
        say("Route to the internet: set")
    else:
        say("Route to the internet: would be set")

    rules = cloud.network.get_security_list(vcn.default_security_list_id).data
    wanted_in = doors(settings.ssh_key)
    wanted_out = [core.EgressSecurityRule(protocol="all", destination="0.0.0.0/0", destination_type="CIDR_BLOCK", description="Everything out")]
    same = {rule_key(r) for r in rules.ingress_security_rules} == {rule_key(r) for r in wanted_in} and {
        rule_key(r) for r in rules.egress_security_rules
    } == {rule_key(r) for r in wanted_out}
    ports = ", ".join(str(rule_key(r)[3][0]) for r in wanted_in if rule_key(r)[3])
    if same:
        say(f"Doors {ports}: there")
    elif not cloud.plan:
        cloud.network.update_security_list(
            rules.id, core.UpdateSecurityListDetails(ingress_security_rules=wanted_in, egress_security_rules=wanted_out)
        )
        say(f"Doors {ports}: set")
    else:
        say(f"Doors {ports}: would be set")

    subnet = first(
        s for s in everything(cloud.network.list_subnets, compartment.id, vcn_id=vcn.id) if s.display_name == NAME and s.lifecycle_state not in GONE
    )
    if subnet:
        say("Subnet: there")
    else:
        subnet = cloud.make(
            "Subnet",
            cloud.network.create_subnet,
            core.CreateSubnetDetails(
                compartment_id=compartment.id,
                vcn_id=vcn.id,
                cidr_block="10.0.0.0/24",
                display_name=NAME,
                dns_label=NAME,
                route_table_id=vcn.default_route_table_id,
                security_list_ids=[vcn.default_security_list_id],
                prohibit_public_ip_on_vnic=False,
                freeform_tags=TAG,
            ),
        )
        if subnet.id:
            subnet = until(lambda: cloud.network.get_subnet(subnet.id).data, is_state("AVAILABLE"), "The subnet", seconds=300)
    return subnet


def own_address(cloud, compartment, settings):
    """A reserved public address: it stays when the machine goes, and everyone's address on the server
    is made of it, so it may never change. Oracle asks nothing for public addresses."""
    ours = first(
        p
        for p in everything(cloud.network.list_public_ips, "REGION", compartment.id, lifetime="RESERVED")
        if p.display_name == NAME and p.lifecycle_state not in GONE
    ) if compartment.id else None
    if ours:
        say(f"Address {ours.ip_address}: there")
        return ours
    if settings.only_keep:
        return None
    ours = cloud.make(
        "Address",
        cloud.network.create_public_ip,
        core.CreatePublicIpDetails(compartment_id=compartment.id, lifetime="RESERVED", display_name=NAME, freeform_tags=TAG),
    )
    if ours.id:
        ours = until(
            lambda: cloud.network.get_public_ip(ours.id).data, is_state("ASSIGNED", "UNASSIGNED", "AVAILABLE"), "The address", seconds=300
        )
        say(f"Address {ours.ip_address}")
    return ours


def server_name(address, settings):
    if settings.name:
        return settings.name, settings.turn_name
    dashed = (address.ip_address or "the-new-address").replace(".", "-")
    return f"{dashed}.sslip.io", f"turn-{dashed}.sslip.io"


def start_script(address, settings):
    """hosting/oracle-setup.sh with its blanks filled in, for the machine's first start."""
    text = (here / "oracle-setup.sh").read_text()
    name, turn = ("", "") if not settings.name else (settings.name, settings.turn_name)
    for key, value in [("terms", "yes"), ("name", name), ("turn", turn), ("ip", address.ip_address or "")]:
        text, count = re.subn(rf"(?m)^{key}=.*$", f"{key}={value}", text, count=1)
        if count != 1:
            raise Stop(f"hosting/oracle-setup.sh has no line {key}= to fill in")
    return base64.b64encode(text.encode()).decode()


def newest_image(cloud, shape=SHAPE):
    """Ubuntu 24.04 as Canonical gives it to Oracle, for Arm or for the small AMD machine. No image from
    the marketplace: those can cost."""
    images = everything(
        cloud.compute.list_images,
        cloud.tenancy,
        operating_system="Canonical Ubuntu",
        operating_system_version="24.04",
        shape=shape,
        sort_by="TIMECREATED",
        sort_order="DESC",
        lifecycle_state="AVAILABLE",
    )
    arm = shape == SHAPE
    image = first(i for i in images if ("aarch64" in i.display_name) == arm and "Minimal" not in i.display_name)
    if image is None:
        raise Stop(f"Oracle has no Ubuntu 24.04 image for {'Arm' if arm else 'the small AMD machine'} in this region?")
    return image


def spare_disk(cloud, compartment, domains):
    """A disk of a machine that is gone, with all the data and secrets. The new machine starts from it."""
    for domain in domains:
        for v in everything(cloud.storage.list_boot_volumes, availability_domain=domain, compartment_id=compartment.id):
            if v.display_name.startswith(NAME) and v.lifecycle_state == "AVAILABLE":
                attached = everything(cloud.compute.list_boot_volume_attachments, domain, compartment.id, boot_volume_id=v.id)
                if not any(a.lifecycle_state in ("ATTACHED", "ATTACHING") for a in attached):
                    return v
    return None


def disk_shape(cloud, disk):
    """The kind of machine that can start from a disk: an Arm disk starts an Arm machine only."""
    if not disk.image_id:
        return SHAPE
    try:
        image = cloud.compute.get_image(disk.image_id).data
    except oci.exceptions.ServiceError as error:
        if error.status != 404:
            raise
        say(f"Disk {disk.display_name}: its image is gone, so it is taken for an Arm disk")
        return SHAPE
    return SHAPE if "aarch64" in (image.display_name or "") else SMALL_SHAPE


def no_room(error):
    """Oracle's answer when no Arm host has room. It changes from hour to hour."""
    text = f"{error.code} {error.message}".lower()
    return error.status == 500 and "capacity" in text


# Between two tries for a machine, and after Oracle said "too many requests": asking more often than
# this gets the whole account rate-limited for a while.
TRY_EVERY = 180
AFTER_TOO_MANY = 600


class Kind:
    """One kind of machine to ask for: the Arm one, or the small AMD one."""

    def __init__(self, shape, source, domains, disk_gb):
        self.shape, self.source, self.domains = shape, source, domains
        if shape == SHAPE:
            self.shape_config = core.LaunchInstanceShapeConfigDetails(ocpus=FREE_OCPUS, memory_in_gbs=FREE_MEMORY_GB)
            self.words = f"{SHAPE} with {FREE_OCPUS} processors, {FREE_MEMORY_GB} GB, a {disk_gb} GB disk"
            self.what = "an Arm machine"
        else:
            self.shape_config = None  # the small machine comes in one size
            self.words = f"{SMALL_SHAPE}, the small AMD machine with 1 GB, a {disk_gb} GB disk"
            self.what = "a small machine"


def kinds_to_ask(cloud, use, settings, domains, disk):
    """What to ask Oracle for, in order: the Arm machine, and after its wait the small one when
    NACRE_SMALL_MACHINE says yes. A disk that was left behind settles it: only the kind of machine that
    can start from it, with everything that is on it."""
    if disk:
        shape = disk_shape(cloud, disk)
        room_for_machine(use, settings, new_disk=False, shape=shape)
        kind = Kind(shape, core.InstanceSourceViaBootVolumeDetails(boot_volume_id=disk.id), [disk.availability_domain], disk.size_in_gbs)
        say(f"Disk {disk.display_name} of a machine that is gone: the new one starts from it, so it is {kind.what}")
        return [kind]
    kinds = []
    for shape, disk_gb in [(SHAPE, settings.disk_gb)] + ([(SMALL_SHAPE, SMALL_DISK_GB)] if settings.small else []):
        room_for_machine(use, settings, new_disk=True, shape=shape)
        image = newest_image(cloud, shape)
        say(f"Image {image.display_name}")
        source = core.InstanceSourceViaImageDetails(image_id=image.id, boot_volume_size_in_gbs=disk_gb, boot_volume_vpus_per_gb=settings.disk_vpus)
        kinds.append(Kind(shape, source, domains, disk_gb))
    return kinds


def launch(cloud, compartment, subnet, address, use, settings, domains, disk):
    """A new machine, in whichever availability domain has room. With a disk that was left behind, it
    starts from that one. When the wait for an Arm machine is over and NACRE_SMALL_MACHINE says yes,
    the small AMD machine is asked for once, in each availability domain."""
    if not settings.letsencrypt:
        raise Stop("A new machine needs your yes to the terms of Let's Encrypt: set NACRE_LETSENCRYPT_TERMS to yes")
    kinds = kinds_to_ask(cloud, use, settings, domains, disk)
    metadata = {"user_data": start_script(address, settings)}
    if settings.ssh_key:
        metadata["ssh_authorized_keys"] = settings.ssh_key
    if cloud.plan:
        say(f"Machine {NAME}: would be made, {kinds[0].words}")
        for kind in kinds[1:]:
            say(f"  or, when Oracle has no room for that in {settings.wait_minutes} minutes, {kind.words}")
        return Planned()
    end = time.monotonic() + settings.wait_minutes * 60
    asking = kinds[0]
    while True:
        throttled = False
        for domain in asking.domains:
            details = core.LaunchInstanceDetails(
                availability_domain=domain,
                compartment_id=compartment.id,
                display_name=NAME,
                shape=asking.shape,
                shape_config=asking.shape_config,
                source_details=asking.source,
                create_vnic_details=core.CreateVnicDetails(
                    subnet_id=subnet.id, assign_public_ip=False, display_name=NAME, hostname_label=NAME, freeform_tags=TAG
                ),
                metadata=metadata,
                freeform_tags=TAG,
                # Monitoring on, so that Oracle and you see that it isn't idle. Management off: with it, the
                # key for this script could run commands on the server, and nothing outside should be able to.
                agent_config=core.LaunchInstanceAgentConfigDetails(is_monitoring_disabled=False, is_management_disabled=True),
                # Only the newer metadata service, which asks for a token first.
                instance_options=core.InstanceOptions(are_legacy_imds_endpoints_disabled=True),
            )
            try:
                machine = cloud.compute.launch_instance(details, retry_strategy=oci.retry.NoneRetryStrategy()).data
            except oci.exceptions.ServiceError as error:
                if no_room(error):
                    say(f"No room in {domain} right now for {asking.what}")
                    continue
                if error.status == 429:
                    say(f"Oracle asks for a pause: {error.message}")
                    throttled = True
                    break
                if error.code == "LimitExceeded":
                    raise Stop(
                        f"Oracle refuses: {error.message} Another machine or disk may be using the free amount, "
                        "or the account's limit for such machines is 0 here"
                    ) from error
                raise
            say(f"Machine {NAME}: made in {domain}, {asking.words}")
            cloud.made.append(f"Machine {NAME}")
            return machine
        if time.monotonic() > end:
            if asking is kinds[-1]:
                return None
            asking = kinds[-1]
            say(f"No room for an Arm machine in {settings.wait_minutes} minutes; asking for the small one instead")
        time.sleep(AFTER_TOO_MANY if throttled else TRY_EVERY)


def give_address(cloud, compartment, machine, address):
    """Puts the reserved address on the machine. Its network card is there before it runs, and the
    start script needs the internet from its first moment."""
    if not machine.id or not address.id:
        return
    attachment = until(
        lambda: first(
            a
            for a in everything(cloud.compute.list_vnic_attachments, compartment.id, instance_id=machine.id)
            if a.lifecycle_state == "ATTACHED" and a.vnic_id
        ),
        bool,
        "The machine's network card",
        seconds=600,
    )
    private = first(p for p in everything(cloud.network.list_private_ips, vnic_id=attachment.vnic_id) if p.is_primary)
    if address.private_ip_id == private.id:
        say(f"Address {address.ip_address}: on the machine")
        return
    cloud.network.update_public_ip(address.id, core.UpdatePublicIpDetails(private_ip_id=private.id))
    until(lambda: cloud.network.get_public_ip(address.id).data, is_state("ASSIGNED"), "The address on the machine", seconds=300)
    say(f"Address {address.ip_address}: put on the machine")


def running(cloud, machine):
    """A machine that runs. Oracle stops idle ones; this starts them again."""
    if not machine.id:
        return machine
    machine = until(
        lambda: cloud.compute.get_instance(machine.id).data,
        is_state("RUNNING", "STOPPED"),
        "The machine",
        seconds=900,
    )
    if machine.lifecycle_state == "STOPPED":
        if cloud.plan:
            say(f"Machine {NAME}: stopped, would be started")
            return machine
        cloud.compute.instance_action(machine.id, "START")
        say(f"Machine {NAME}: was stopped, starting it")
        machine = until(lambda: cloud.compute.get_instance(machine.id).data, is_state("RUNNING"), "The machine", seconds=600)
    size = machine.shape_config
    say(f"Machine {NAME}: runs, {machine.shape}" + (f" with {size.ocpus:g} processors and {size.memory_in_gbs:g} GB" if size else ""))
    too_big = machine.shape != SHAPE or not size or size.ocpus > FREE_OCPUS or size.memory_in_gbs > FREE_MEMORY_GB
    if machine.shape != SMALL_SHAPE and too_big:
        print(f"::warning title=This costs money::The machine is bigger than the free {FREE_OCPUS} processors and {FREE_MEMORY_GB} GB of {SHAPE}")
    return machine


def tell_github(address, name, machine_state, env=os.environ):
    """The address for the workflow, and a summary on the run's page."""
    if path := env.get("GITHUB_OUTPUT"):
        with open(path, "a") as out:
            out.write(f"address={name}\nip={address.ip_address if address else ''}\nmachine={machine_state}\n")
    if path := env.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as out:
            if machine_state == "running":
                out.write(f"The server runs at **{name}**. In the app, enter that as the server.\n")
            elif machine_state == "waiting":
                out.write(f"Oracle has no room for the machine right now. The next run asks again. The address will be **{name}**.\n")
            else:
                out.write(f"Machine: {machine_state}. Address: {name}.\n")


def run(cloud, settings, env=os.environ):
    home_region(cloud)
    every = compartments(cloud)
    ours = own_compartment(cloud, every)
    machine = find_machine(cloud, ours)
    domains = [d.name for d in everything(cloud.identity.list_availability_domains, cloud.tenancy)]
    disk = disk_of(cloud, ours, machine) or (spare_disk(cloud, ours, domains) if ours.id and not machine else None)
    use = usage(cloud, every, machine, disk, domains)
    address = own_address(cloud, ours, settings)
    if address is None:
        say("No address was asked for yet, so there is nothing to look after. Run the workflow Oracle by hand once")
        return 0
    name, _ = server_name(address, settings)
    subnet = own_network(cloud, ours, use, settings)

    if machine:
        say(f"Machine {NAME}: there, {machine.lifecycle_state.lower()}")
    else:
        machine = launch(cloud, ours, subnet, address, use, settings, domains, disk)
    if machine is None:
        say(f"Oracle has no room for the machine right now. Asked for {settings.wait_minutes} minutes; the next run asks again")
        print(f"::warning title=No room at Oracle yet::The next run of this workflow asks again. The server will be {name}")
        tell_github(address, name, "waiting", env)
        return 0
    give_address(cloud, ours, machine, address)
    machine = running(cloud, machine)
    state = "planned" if cloud.plan else ("running" if machine.lifecycle_state == "RUNNING" else machine.lifecycle_state.lower())
    tell_github(address, name, state, env)
    if cloud.plan:
        say("That was the plan. Nothing was made")
    else:
        say(f"Ready. In the app, enter {name} as the server. The machine gets the branch deployment by itself, "
            "once the workflow Server passed for it")
    return 0


def main(argv=None, cloud=None, env=os.environ):
    parser = argparse.ArgumentParser(description="Makes the Nacre server on Oracle's cloud, out of what is free for good")
    parser.add_argument("--plan", action="store_true", help="only say what would be done")
    args = parser.parse_args(argv)
    try:
        settings = Settings(env)
        if settings.only_keep and cloud is None and not env.get("OCI_CLI_USER"):
            say("No key for Oracle in the secrets yet, so nothing to look after")
            return 0
        if cloud is None:
            cloud = Cloud.from_config(account(env), args.plan)
        return run(cloud, settings, env)
    except Stop as why:
        say(f"Stopped: {why}")
        print(f"::error title=Oracle::{why}")
        return 1
    except oci.exceptions.ServiceError as error:
        say(f"Oracle answered {error.status} {error.code}: {error.message}")
        print(f"::error title=Oracle::{error.status} {error.code}: {error.message}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
