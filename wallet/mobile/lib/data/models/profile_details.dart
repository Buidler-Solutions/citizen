class ProfileDetails {
  final String fullName;
  final String email;
  final String address;
  final String profession;

  const ProfileDetails({
    this.fullName = '',
    this.email = '',
    this.address = '',
    this.profession = '',
  });

  ProfileDetails copyWith({
    String? fullName,
    String? email,
    String? address,
    String? profession,
  }) {
    return ProfileDetails(
      fullName: fullName ?? this.fullName,
      email: email ?? this.email,
      address: address ?? this.address,
      profession: profession ?? this.profession,
    );
  }

  Map<String, dynamic> toJson() => {
        'fullName': fullName,
        'email': email,
        'address': address,
        'profession': profession,
      };

  factory ProfileDetails.fromJson(Map<String, dynamic> json) {
    return ProfileDetails(
      fullName: json['fullName'] as String? ?? '',
      email: json['email'] as String? ?? '',
      address: json['address'] as String? ?? '',
      profession: json['profession'] as String? ?? '',
    );
  }
}
